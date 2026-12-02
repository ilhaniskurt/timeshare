#![cfg(feature = "testing")]
//! The hook use cases: activity, guard, session start and end.

mod common;

use common::{
    MAIN, WT, hold, identity, name, project, running, running_variant, stored_opt, svc,
    with_variant, world,
};
use std::path::Path;
use std::time::Duration;
use timeshare_app::ports::config::ConfigError;
use timeshare_app::ports::git::GitError;
use timeshare_app::ports::session::{CallerHint, CallerIdentity, IdSourceKind, IdentityError};
use timeshare_app::ports::store::{StateStore, StoreError};
use timeshare_app::runtime::GuardFacts;
use timeshare_app::testing::{self, TestResult, World};
use timeshare_app::usecases::activity::{
    ActivityKind, record_activity, record_work_dir, track_activity,
};
use timeshare_app::usecases::guard::guard_command;
use timeshare_app::usecases::session_hooks::{
    EndReason, StartContext, session_end, session_start, subagent_start,
};
use timeshare_domain::claim::Claim;
use timeshare_domain::event::EventKind;
use timeshare_domain::guard::GuardShape;
use timeshare_domain::ids::SessionId;
use timeshare_domain::instance::{Instance, InstanceState, StopReason, VariantOrigin};
use timeshare_domain::session::{Activity, HolderKind, Session, SessionKey};
use timeshare_domain::time::Timestamp;

const MIN: Duration = Duration::from_secs(60);
const PID: u32 = 5000;

fn hint() -> CallerHint {
    CallerHint::default()
}

/// An agent anchored at `PID` whose current session id is `id`.
fn caller(id: &str) -> CallerIdentity {
    CallerIdentity {
        session_id: SessionId(id.into()),
        label: id.into(),
        kind: HolderKind::Agent,
        anchor: Some(identity(PID)),
        source: IdSourceKind::HookStdin,
    }
}

fn key() -> SessionKey {
    caller("any").key()
}

#[track_caller]
fn session(world: &World) -> TestResult<Session> {
    Ok(world.store().session(&key())?.ok_or("no stored session")?)
}

/// Makes the caller resolve to `caller(id)`, with a live anchor process.
fn set_caller(world: &World, id: &str) {
    world.processes().add_live(identity(PID));
    world.sessions().set_caller(Ok(caller(id)));
}

/// Stores the caller's session with `activity`, and makes the caller resolve to it.
#[track_caller]
fn put_session(world: &World, id: &str, activity: Activity) -> TestResult {
    set_caller(world, id);
    world.store().put_session(&Session {
        session_id: SessionId(id.into()),
        label: id.into(),
        anchor: Some(identity(PID)),
        activity,
        ..testing::session(key(), world.deps().clock.now())
    })?;
    Ok(())
}

/// A session that has been idle for `idle` already.
#[track_caller]
fn put_idle_session(world: &World, id: &str, idle: Duration) -> TestResult {
    let since = Timestamp(world.deps().clock.now().0 - u64::try_from(idle.as_millis())?);
    put_session(world, id, Activity::Idle { since })?;
    Ok(())
}

#[track_caller]
fn claim(world: &World, inst: &mut Instance) -> TestResult {
    inst.holders.push(Claim {
        session: key(),
        since: world.deps().clock.now(),
        note: None,
        mismatch: None,
        event_cursor: 0,
        rss_at_join: None,
    });
    world.store().put_instance(inst)?;
    Ok(())
}

#[test]
fn activity_without_session_writes_nothing() -> TestResult {
    let world = world(&[svc("web")], &[]);
    set_caller(&world, "s-1");
    world.store().require_project_lock(world.lock());
    let deps = world.deps();
    // A session read needs no lock: taking the sessions lock again would panic.
    let _held = deps.lock.sessions()?;

    for kind in [ActivityKind::Active, ActivityKind::Idle] {
        assert_eq!(record_activity(&deps, &hint(), kind, None), Ok(None));
    }

    assert_eq!(world.store().sessions()?, Vec::<Session>::new());
    assert_eq!(
        world.events().all(),
        Vec::<timeshare_domain::event::Event>::new()
    );
    Ok(())
}

#[test]
fn stop_marks_idle_prompt_marks_active() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let deps = world.deps();
    put_session(
        &world,
        "s-1",
        Activity::Active {
            since: deps.clock.now(),
        },
    )?;
    world.store().require_project_lock(world.lock());

    world.clock().advance(5 * MIN);
    let idle_at = deps.clock.now();
    assert_eq!(
        record_activity(&deps, &hint(), ActivityKind::Idle, None),
        Ok(None)
    );
    assert_eq!(session(&world)?.activity, Activity::Idle { since: idle_at });

    // A second Stop keeps the first idle time.
    world.clock().advance(MIN);
    record_activity(&deps, &hint(), ActivityKind::Idle, None)?;
    assert_eq!(session(&world)?.activity, Activity::Idle { since: idle_at });

    world.clock().advance(MIN);
    let active_at = deps.clock.now();
    assert_eq!(
        record_activity(&deps, &hint(), ActivityKind::Active, None),
        Ok(None),
        "a session that was not parked gets no message"
    );
    let after = session(&world)?;
    assert_eq!(after.activity, Activity::Active { since: active_at });
    assert_eq!(after.last_command_at, active_at);
    Ok(())
}

#[test]
fn activity_refreshes_the_session_id_of_an_anchor() -> TestResult {
    let world = world(&[svc("web")], &[]);
    put_session(
        &world,
        "before-clear",
        Activity::Active {
            since: Timestamp(0),
        },
    )?;
    set_caller(&world, "after-clear");

    record_activity(&world.deps(), &hint(), ActivityKind::Active, None)?;

    let after = session(&world)?;
    assert_eq!(after.session_id, SessionId("after-clear".into()));
    assert_eq!(after.label, "after-clear");
    assert_eq!(world.store().sessions()?.len(), 1);
    Ok(())
}

#[test]
fn parked_session_revived_message() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    put_idle_session(&world, "s-1", 31 * MIN)?;
    let mut web = running(&world, "web", MAIN, 100)?;
    claim(&world, &mut web)?;
    let mut api = running(&world, "api", MAIN, 200)?;
    claim(&world, &mut api)?;
    let before = world.store().instances()?;
    world.store().require_project_lock(world.lock());

    let message = record_activity(&world.deps(), &hint(), ActivityKind::Active, None)?;

    assert_eq!(
        message.as_deref(),
        Some("[timeshare] instance api revived\ninstance web revived")
    );
    assert!(matches!(session(&world)?.activity, Activity::Active { .. }));
    assert_eq!(world.store().instances()?, before, "no instance changes");
    assert_eq!(
        world.events().all(),
        Vec::<timeshare_domain::event::Event>::new()
    );

    // Now Live: the next prompt says nothing.
    assert_eq!(
        record_activity(&world.deps(), &hint(), ActivityKind::Active, None),
        Ok(None)
    );
    Ok(())
}

#[test]
fn parked_with_stopped_instance_tells_to_up() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    put_idle_session(&world, "s-1", 31 * MIN)?;
    let mut web = running(&world, "web", MAIN, 100)?;
    web.state = InstanceState::Stopped {
        reason: StopReason::Swept,
    };
    claim(&world, &mut web)?;
    let mut api = running(&world, "api", MAIN, 200)?;
    claim(&world, &mut api)?;

    let message = record_activity(&world.deps(), &hint(), ActivityKind::Active, None)?;

    assert_eq!(
        message.as_deref(),
        Some("[timeshare] instance api revived\ninstance web stopped; run: timeshare up web")
    );
    Ok(())
}

#[test]
fn parked_with_crashed_instance_says_crashed() -> TestResult {
    let world = world(&[svc("web")], &[]);
    put_idle_session(&world, "s-1", 31 * MIN)?;
    let mut web = running(&world, "web", MAIN, 100)?;
    web.state = InstanceState::Crashed;
    claim(&world, &mut web)?;

    let message = record_activity(&world.deps(), &hint(), ActivityKind::Active, None)?;

    assert_eq!(
        message.as_deref(),
        Some("[timeshare] instance web crashed; run: timeshare up web")
    );
    Ok(())
}

#[test]
fn parked_with_stopping_instance_says_stopping() -> TestResult {
    let world = world(&[svc("web")], &[]);
    put_idle_session(&world, "s-1", 31 * MIN)?;
    let mut web = running(&world, "web", MAIN, 100)?;
    web.state = InstanceState::Stopping {
        reason: StopReason::Requested,
    };
    claim(&world, &mut web)?;

    let message = record_activity(&world.deps(), &hint(), ActivityKind::Active, None)?;

    assert_eq!(
        message.as_deref(),
        Some("[timeshare] instance web is stopping; run: timeshare up web in a moment")
    );
    Ok(())
}

#[test]
fn parked_with_a_stopped_variant_instance_names_the_variant_in_the_command() -> TestResult {
    let world = world(&[svc("api")], &[]);
    with_variant(&world, "testdb", None, &[])?;
    put_idle_session(&world, "s-1", 31 * MIN)?;
    let mut api = running_variant(&world, "api", MAIN, 100, "testdb")?;
    api.state = InstanceState::Stopped {
        reason: StopReason::Swept,
    };
    claim(&world, &mut api)?;

    let message = record_activity(&world.deps(), &hint(), ActivityKind::Active, None)?;

    assert_eq!(
        message.as_deref(),
        Some(
            "[timeshare] instance api (variant testdb) stopped; run: timeshare up api --variant testdb"
        )
    );
    Ok(())
}

#[test]
fn parked_with_a_crashed_or_stopping_variant_instance_names_the_variant() -> TestResult {
    let world = world(&[svc("api"), svc("web")], &[]);
    with_variant(&world, "testdb", None, &[])?;
    put_idle_session(&world, "s-1", 31 * MIN)?;
    let mut api = running_variant(&world, "api", MAIN, 100, "testdb")?;
    api.state = InstanceState::Crashed;
    claim(&world, &mut api)?;
    let mut web = running_variant(&world, "web", MAIN, 200, "testdb")?;
    web.state = InstanceState::Stopping {
        reason: StopReason::Requested,
    };
    claim(&world, &mut web)?;

    let message = record_activity(&world.deps(), &hint(), ActivityKind::Active, None)?;

    assert_eq!(
        message.as_deref(),
        Some(
            "[timeshare] instance api (variant testdb) crashed; run: timeshare up api --variant testdb\ninstance web (variant testdb) is stopping; run: timeshare up web --variant testdb in a moment"
        )
    );
    Ok(())
}

#[test]
fn parked_with_a_stopped_adhoc_instance_says_the_env_is_needed_without_a_value() -> TestResult {
    let world = world(&[svc("api")], &[]);
    put_idle_session(&world, "s-1", 31 * MIN)?;
    let mut api = running_variant(&world, "api", MAIN, 100, "scratch")?;
    api.variant_origin = VariantOrigin::AdHoc;
    api.env_overrides = [("SECRET".to_owned(), "hunter2".to_owned())].into();
    api.state = InstanceState::Stopped {
        reason: StopReason::Swept,
    };
    claim(&world, &mut api)?;

    let message =
        record_activity(&world.deps(), &hint(), ActivityKind::Active, None)?.ok_or("no message")?;

    assert_eq!(
        message,
        "[timeshare] instance api (variant scratch) stopped; run: timeshare up api --variant scratch --env …"
    );
    assert!(!message.contains("hunter2"), "{message}");
    Ok(())
}

#[test]
fn parked_with_a_running_variant_instance_says_revived_with_its_variant() -> TestResult {
    let world = world(&[svc("api")], &[]);
    with_variant(&world, "testdb", None, &[])?;
    put_idle_session(&world, "s-1", 31 * MIN)?;
    let mut api = running_variant(&world, "api", MAIN, 100, "testdb")?;
    claim(&world, &mut api)?;

    let message = record_activity(&world.deps(), &hint(), ActivityKind::Active, None)?;

    assert_eq!(
        message.as_deref(),
        Some("[timeshare] instance api (variant testdb) revived")
    );
    Ok(())
}

#[test]
fn parked_with_starting_or_restarting_instance_says_revived() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    put_idle_session(&world, "s-1", 31 * MIN)?;
    let mut web = running(&world, "web", MAIN, 100)?;
    web.state = InstanceState::Starting;
    claim(&world, &mut web)?;
    let mut api = running(&world, "api", MAIN, 200)?;
    api.state = InstanceState::Restarting;
    claim(&world, &mut api)?;

    let message = record_activity(&world.deps(), &hint(), ActivityKind::Active, None)?;

    assert_eq!(
        message.as_deref(),
        Some("[timeshare] instance api revived\ninstance web revived")
    );
    Ok(())
}

#[test]
fn idle_after_idle_writes_nothing() -> TestResult {
    let world = world(&[svc("web")], &[]);
    put_session(
        &world,
        "s-1",
        Activity::Idle {
            since: Timestamp(0),
        },
    )?;
    let puts = world.store().session_puts();
    world.clock().advance(MIN);

    record_activity(&world.deps(), &hint(), ActivityKind::Idle, None)?;

    assert_eq!(world.store().session_puts(), puts);
    Ok(())
}

#[test]
fn parked_session_without_claims_gets_no_message() -> TestResult {
    let world = world(&[svc("web")], &[]);
    put_idle_session(&world, "s-1", 31 * MIN)?;
    // Another session's claim is not ours.
    let mut web = running(&world, "web", MAIN, 100)?;
    web.holders.push(Claim {
        session: SessionKey::Id(SessionId("other".into())),
        since: Timestamp(0),
        note: None,
        mismatch: None,
        event_cursor: 0,
        rss_at_join: None,
    });
    world.store().put_instance(&web)?;

    assert_eq!(
        record_activity(&world.deps(), &hint(), ActivityKind::Active, None),
        Ok(None)
    );
    Ok(())
}

#[test]
fn guard_denies_service_launch_with_up_hint() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let deps = world.deps();
    // The guard takes no lock and reads no store.
    let _sessions = deps.lock.sessions()?;
    world.store().fail_next(StoreError::Io("down".into()));

    let verdict = guard_command(&deps, MAIN.as_ref(), "FOO=1 fake-server --port 3000");

    let denial = verdict?.ok_or("the launch was not denied")?;
    assert_eq!(denial.service, name("web"));
    assert_eq!(denial.shape, GuardShape::Direct);
    assert!(
        denial.reason.contains("`timeshare up web`"),
        "{}",
        denial.reason
    );
    assert_eq!(world.lock().project_count(&project()), 0);
    Ok(())
}

#[test]
fn denial_names_up_the_variant_path_and_stop() -> TestResult {
    let world = world(&[svc("api")], &[]);
    with_variant(&world, "testdb", None, &[])?;

    let denial = guard_command(&world.deps(), MAIN.as_ref(), "fake-server --port 3000")?
        .ok_or("the launch was not denied")?;

    assert_eq!(
        denial.reason,
        "api is a dev service of this project. timeshare runs it for all sessions, so do not \
start it directly, through a wrapper script, with npx, or from the build output.\n\
- To use it: MCP tool `up` with services [\"api\"], or `timeshare up api`. It returns the URL.\n\
- For a separate instance with other settings (for example a test database):\n  \
`timeshare up api --variant <name>`. Variants here: testdb. Other env: add `--env KEY=VALUE` (a new \
name makes an ad hoc variant).\n\
- If neither does what you need, stop and report that to the user or to the agent that \
gave you this task. Do not start the service a different way."
    );
    Ok(())
}

#[test]
fn denial_lists_the_variants_in_sorted_order() -> TestResult {
    let world = world(&[svc("api")], &[]);
    with_variant(&world, "zeta", None, &[])?;
    with_variant(&world, "alpha", None, &[])?;

    let denial = guard_command(&world.deps(), MAIN.as_ref(), "fake-server --port 3000")?
        .ok_or("the launch was not denied")?;

    assert!(
        denial
            .reason
            .contains(" Variants here: alpha, zeta. Other env: add `--env KEY=VALUE` (a new name makes an ad hoc variant)."),
        "{}",
        denial.reason
    );
    Ok(())
}

#[test]
fn denial_without_variants_says_so() -> TestResult {
    let world = world(&[svc("api")], &[]);

    let denial = guard_command(&world.deps(), MAIN.as_ref(), "fake-server --port 3000")?
        .ok_or("the launch was not denied")?;

    assert!(
        denial.reason.contains(
            "This project has no variant in timeshare.toml; a new name with env makes one: \
`timeshare up api --variant <new-name> --env KEY=VALUE`."
        ),
        "{}",
        denial.reason
    );
    assert!(
        !denial.reason.contains("Variants here") && !denial.reason.contains("Other env"),
        "{}",
        denial.reason
    );
    assert!(
        !denial.reason.contains("--variant <name>"),
        "an unknown name is a usage error: {}",
        denial.reason
    );
    Ok(())
}

#[test]
fn denial_has_no_workaround_words() -> TestResult {
    let mut web = svc("web");
    web.guard = vec!["scripts/dev.sh".into()];
    let world = world(&[svc("api"), web], &[]);
    with_variant(&world, "testdb", None, &[])?;
    let deps = world.deps();

    for command in ["fake-server --port 3000", "./scripts/dev.sh"] {
        let denial = guard_command(&deps, MAIN.as_ref(), command)?
            .ok_or_else(|| format!("not denied: {command}"))?;
        for word in ["dll directly", "TIMESHARE_", "bypass"] {
            assert!(!denial.reason.contains(word), "{word}: {}", denial.reason);
        }
    }
    Ok(())
}

#[test]
fn denial_names_the_service_in_every_command() -> TestResult {
    let world = world(&[svc("web")], &[]);

    let denial = guard_command(
        &world.deps(),
        MAIN.as_ref(),
        "FOO=1 fake-server --port 3000",
    )?
    .ok_or("the launch was not denied")?;

    assert!(denial.reason.starts_with("web is a dev service"));
    assert!(denial.reason.contains("services [\"web\"]"));
    assert!(denial.reason.contains("`timeshare up web`"));
    assert!(
        denial
            .reason
            .contains("`timeshare up web --variant <new-name> --env KEY=VALUE`")
    );
    Ok(())
}

#[test]
fn guard_denial_of_a_guard_pattern_has_the_script_shape() -> TestResult {
    let mut web = svc("web");
    web.guard = vec!["scripts/dev.sh".into()];
    let world = world(&[web], &[]);

    let denial = guard_command(&world.deps(), MAIN.as_ref(), "./scripts/dev.sh")?
        .ok_or("the script was not denied")?;

    assert_eq!(denial.shape, GuardShape::Script);
    assert_eq!(denial.service, name("web"));
    assert!(denial.reason.starts_with("web is a dev service"));
    Ok(())
}

#[test]
fn guard_denial_of_a_wrapper_script_has_the_wrapper_shape() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let deps = world.deps();

    for command in [
        "nohup ./with-db.sh fake-server --port 3000",
        "/abs/tmp/with-db.sh fake-server --port 3000",
        "bash with-db.sh fake-server",
    ] {
        let denial = guard_command(&deps, MAIN.as_ref(), command)?
            .ok_or_else(|| format!("not denied: {command}"))?;
        assert_eq!(denial.shape, GuardShape::Wrapper, "{command}");
        assert_eq!(denial.service, name("web"), "{command}");
    }
    for command in [
        "echo ./with-db.sh fake-server",
        "grep -rn fake-server src",
        "./a.sh ./b.sh fake-server",
        "./run-tests.sh cargo test",
        "./with-db.sh",
        "/bin/echo fake-server",
        "/usr/bin/grep -rn fake-server src",
        "/usr/local/bin/tool fake-server",
    ] {
        assert_eq!(
            guard_command(&deps, MAIN.as_ref(), command),
            Ok(None),
            "{command}"
        );
    }
    Ok(())
}

#[test]
fn guard_gives_a_runtime_the_facts_of_its_service() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    let deps = world.deps();
    assert_eq!(
        guard_command(&deps, MAIN.as_ref(), "served --port 1"),
        Ok(None)
    );

    world.config().set_guard_facts(
        "web",
        GuardFacts {
            script_body: Some("served".into()),
        },
    );

    let denial = guard_command(&deps, MAIN.as_ref(), "served --port 1")?
        .ok_or("the binary of the script was not denied")?;
    assert_eq!(denial.shape, GuardShape::Binary);
    assert_eq!(denial.service, name("web"));
    // The facts of one service never reach another.
    let other = guard_command(&deps, MAIN.as_ref(), "echo served")?;
    assert_eq!(other, None);
    Ok(())
}

#[test]
fn guard_denies_a_guard_pattern() -> TestResult {
    let mut web = svc("web");
    web.guard = vec!["scripts/dev.sh".into()];
    let world = world(&[web], &[]);
    let deps = world.deps();

    for command in [
        "./scripts/dev.sh",
        "bash scripts/dev.sh --fast",
        "cd scripts && ./dev.sh",
        "/w/main/scripts/dev.sh",
    ] {
        let denial = guard_command(&deps, MAIN.as_ref(), command)
            .ok()
            .flatten()
            .ok_or_else(|| format!("not denied: {command}"))?;
        assert!(
            denial.reason.contains("`timeshare up web`"),
            "{command}: {}",
            denial.reason
        );
    }
    assert_eq!(
        guard_command(&deps, MAIN.as_ref(), "./scripts/other.sh"),
        Ok(None)
    );
    assert_eq!(
        guard_command(&deps, MAIN.as_ref(), "cat scripts/dev.sh"),
        Ok(None)
    );
    Ok(())
}

#[test]
fn guard_ignores_disabled_services() {
    let mut off = svc("web");
    off.enabled = false;
    let world = world(&[off], &[]);

    assert_eq!(
        guard_command(&world.deps(), MAIN.as_ref(), "fake-server --port 3000"),
        Ok(None)
    );
}

#[test]
fn guard_allows_build() {
    let world = world(&[svc("web")], &[]);
    let deps = world.deps();

    for command in ["cargo build", "ls -la", "echo fake-server", ""] {
        assert_eq!(
            guard_command(&deps, MAIN.as_ref(), command),
            Ok(None),
            "{command:?}"
        );
    }
}

#[test]
fn guard_outside_project_allows() {
    let world = world(&[svc("web")], &[]);

    assert_eq!(
        guard_command(
            &world.deps(),
            "/elsewhere".as_ref(),
            "fake-server --port 3000"
        ),
        Ok(None)
    );
}

#[test]
fn guard_never_denies_on_a_broken_config() {
    let world = world(&[svc("web")], &[]);
    world.config().set_error(
        MAIN,
        ConfigError {
            file: None,
            key: None,
            message: "broken".into(),
        },
    );

    assert_eq!(
        guard_command(&world.deps(), MAIN.as_ref(), "fake-server --port 3000"),
        Ok(None)
    );
}

#[test]
fn session_start_registers_anchor_mapping() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let deps = world.deps();
    set_caller(&world, "sess-a");
    world.store().require_project_lock(world.lock());

    session_start(&deps, MAIN.as_ref(), &hint())?;

    let first = session(&world)?;
    assert_eq!(first.session_id, SessionId("sess-a".into()));
    assert!(matches!(first.activity, Activity::Active { .. }));
    assert_eq!(first.anchor, Some(identity(PID)));

    // /clear: same anchor, new session id. The one record follows it.
    world.clock().advance(MIN);
    set_caller(&world, "sess-b");
    session_start(&deps, MAIN.as_ref(), &hint())?;

    let sessions = world.store().sessions()?;
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].key, key());
    assert_eq!(sessions[0].session_id, SessionId("sess-b".into()));
    assert!(!world.lock().sessions_held());
    Ok(())
}

#[test]
fn session_start_records_cwd() -> TestResult {
    let world = world(&[svc("web")], &[]);
    set_caller(&world, "sess-a");
    world.store().require_project_lock(world.lock());

    session_start(&world.deps(), MAIN.as_ref(), &hint())?;

    assert_eq!(session(&world)?.cwd.as_deref(), Some(Path::new(MAIN)));
    Ok(())
}

#[test]
fn a_changed_cwd_is_written_within_the_refresh_window() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let deps = world.deps();
    let active = Activity::Active {
        since: deps.clock.now(),
    };
    put_session(&world, "s-1", active)?;
    track_activity(&deps, &hint(), ActivityKind::Active, Some(MAIN.as_ref()))?;
    let puts = world.store().session_puts();

    world.clock().advance(Duration::from_secs(1));
    track_activity(&deps, &hint(), ActivityKind::Active, Some(MAIN.as_ref()))?;
    assert_eq!(world.store().session_puts(), puts, "same cwd: no write");

    world.clock().advance(Duration::from_secs(1));
    track_activity(&deps, &hint(), ActivityKind::Active, Some(WT.as_ref()))?;
    assert_eq!(world.store().session_puts(), puts + 1, "new cwd: written");
    assert_eq!(session(&world)?.cwd.as_deref(), Some(Path::new(WT)));
    Ok(())
}

#[test]
fn hook_without_cwd_keeps_the_dir() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let deps = world.deps();
    let active = Activity::Active {
        since: deps.clock.now(),
    };
    put_session(&world, "s-1", active)?;
    track_activity(&deps, &hint(), ActivityKind::Active, Some(MAIN.as_ref()))?;

    world.clock().advance(MIN);
    track_activity(&deps, &hint(), ActivityKind::Active, None)?;
    track_activity(&deps, &hint(), ActivityKind::Idle, None)?;

    assert_eq!(session(&world)?.cwd.as_deref(), Some(Path::new(MAIN)));
    Ok(())
}

#[test]
fn record_work_dir_wins_over_the_hook_cwd() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let deps = world.deps();
    let active = Activity::Active {
        since: deps.clock.now(),
    };
    put_session(&world, "s-1", active)?;
    track_activity(&deps, &hint(), ActivityKind::Active, Some(MAIN.as_ref()))?;

    record_work_dir(&deps, &hint(), WT.as_ref())?;
    world.clock().advance(MIN);
    track_activity(&deps, &hint(), ActivityKind::Active, Some(MAIN.as_ref()))?;
    assert_eq!(session(&world)?.working_dir(), Some(Path::new(WT)));

    track_activity(
        &deps,
        &hint(),
        ActivityKind::Active,
        Some("/w/other".as_ref()),
    )?;
    assert_eq!(
        session(&world)?.working_dir(),
        Some(Path::new("/w/other")),
        "another hook cwd ends the work dir"
    );
    Ok(())
}

#[test]
fn a_first_hook_cwd_keeps_the_work_dir_of_up() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let deps = world.deps();
    let active = Activity::Active {
        since: deps.clock.now(),
    };
    put_session(&world, "s-1", active)?;
    assert_eq!(session(&world)?.cwd, None);

    record_work_dir(&deps, &hint(), WT.as_ref())?;
    world.clock().advance(MIN);
    track_activity(&deps, &hint(), ActivityKind::Active, Some(MAIN.as_ref()))?;

    let stored = session(&world)?;
    assert_eq!(stored.cwd.as_deref(), Some(Path::new(MAIN)));
    assert_eq!(stored.working_dir(), Some(Path::new(WT)));
    Ok(())
}

#[test]
fn record_work_dir_never_creates_a_session() -> TestResult {
    let world = world(&[svc("web")], &[]);
    set_caller(&world, "s-1");

    record_work_dir(&world.deps(), &hint(), WT.as_ref())?;

    assert_eq!(world.store().sessions()?, Vec::<Session>::new());
    Ok(())
}

#[test]
fn start_starts_the_dir_over_inside_the_refresh_window() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let deps = world.deps();
    let active = Activity::Active {
        since: deps.clock.now(),
    };
    put_session(&world, "s-1", active)?;
    track_activity(&deps, &hint(), ActivityKind::Active, Some(MAIN.as_ref()))?;
    record_work_dir(&deps, &hint(), WT.as_ref())?;
    let puts = world.store().session_puts();

    track_activity(&deps, &hint(), ActivityKind::Start, Some(MAIN.as_ref()))?;

    let stored = session(&world)?;
    assert_eq!(stored.working_dir(), Some(Path::new(MAIN)), "{stored:?}");
    assert_eq!(world.store().session_puts(), puts + 1);
    Ok(())
}

#[test]
fn start_never_creates_a_session() -> TestResult {
    let world = world(&[svc("web")], &[]);
    set_caller(&world, "s-1");

    let tracked = track_activity(
        &world.deps(),
        &hint(),
        ActivityKind::Start,
        Some(MAIN.as_ref()),
    )?;

    assert_eq!(tracked, None);
    assert_eq!(world.store().sessions()?, Vec::<Session>::new());
    Ok(())
}

#[test]
fn session_start_returns_the_context_block() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut web = running(&world, "web", MAIN, 100)?;
    claim(&world, &mut web)?;
    set_caller(&world, "sess-a");

    let block = session_start(&world.deps(), MAIN.as_ref(), &hint())?
        .instances
        .ok_or("a running instance gives a block")?;

    assert!(
        block.starts_with("[timeshare] Shared dev servers for this project:\n"),
        "{block}"
    );
    assert!(block.contains("timeshare: web running at"), "{block}");
    Ok(())
}

#[test]
fn session_start_gives_the_intro_when_nothing_runs() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    set_caller(&world, "sess-a");

    let context = session_start(&world.deps(), MAIN.as_ref(), &hint())?;

    assert_eq!(context.instances, None);
    let block = context
        .intro
        .ok_or("a project with services gives the intro")?;
    let lines: Vec<&str> = block.lines().collect();
    assert_eq!(
        lines,
        [
            "[timeshare] This project's dev servers run through timeshare. Services: api, web.",
            "[timeshare] To use one: MCP tool `up` or `timeshare up <service>`. It returns the URL. Do not start a service directly.",
            "[timeshare] For a separate instance with other settings (for example a test database): `up <service> --variant NAME --env KEY=VALUE` makes one.",
            "[timeshare] When you have finished: `leave`. To free the port immediately: `leave` with now.",
            "[timeshare] Tell each subagent that needs a server to use timeshare.",
        ]
    );
    Ok(())
}

#[test]
fn the_intro_without_a_variant_in_the_config_says_how_to_make_one() -> TestResult {
    let world = world(&[svc("web")], &[]);
    set_caller(&world, "sess-a");
    let line = "[timeshare] For a separate instance with other settings (for example a test database): `up <service> --variant NAME --env KEY=VALUE` makes one.";

    let main = session_start(&world.deps(), MAIN.as_ref(), &hint())?
        .intro
        .ok_or("no main intro")?;
    let subagent = subagent_start(&world.deps(), MAIN.as_ref(), &hint())?
        .intro
        .ok_or("no subagent intro")?;

    assert_eq!(main.lines().filter(|l| *l == line).count(), 1, "{main}");
    assert_eq!(
        subagent.lines().filter(|l| *l == line).count(),
        1,
        "{subagent}"
    );
    Ok(())
}

#[test]
fn session_start_gives_the_intro_and_the_instance_lines_apart() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut web = running(&world, "web", MAIN, 100)?;
    claim(&world, &mut web)?;
    set_caller(&world, "sess-a");

    let context = session_start(&world.deps(), MAIN.as_ref(), &hint())?;

    let intro = context.intro.ok_or("the intro is missing")?;
    assert_eq!(intro.lines().count(), 5, "{intro}");
    assert!(
        intro.starts_with("[timeshare] This project's dev servers run through timeshare."),
        "{intro}"
    );
    let instances = context.instances.ok_or("the instance block is missing")?;
    let lines: Vec<&str> = instances.lines().collect();
    assert_eq!(lines[0], "[timeshare] Shared dev servers for this project:");
    assert!(
        lines[1].starts_with("timeshare: web running at"),
        "{instances}"
    );
    Ok(())
}

#[test]
fn session_start_intro_leaves_out_disabled_services() -> TestResult {
    let mut off = svc("worker");
    off.enabled = false;
    let world = world(&[svc("web"), off], &[]);
    set_caller(&world, "sess-a");

    let block = session_start(&world.deps(), MAIN.as_ref(), &hint())?
        .intro
        .ok_or("an enabled service gives the intro")?;

    assert!(block.contains("Services: web."), "{block}");
    assert!(!block.contains("worker"), "{block}");
    Ok(())
}

#[test]
fn session_start_gives_no_intro_when_no_service_is_enabled() {
    let mut off = svc("web");
    off.enabled = false;
    let world = world(&[off], &[]);
    set_caller(&world, "sess-a");

    assert_eq!(
        session_start(&world.deps(), MAIN.as_ref(), &hint()),
        Ok(StartContext::default())
    );
}

#[test]
fn intro_is_complete_when_the_instance_block_is_cut() -> TestResult {
    let names: Vec<String> = (0..30).map(|i| format!("svc{i:02}")).collect();
    let services: Vec<_> = names.iter().map(|n| svc(n)).collect();
    let world = world(&services, &[]);
    for (i, name) in names.iter().enumerate() {
        running(&world, name, MAIN, 1000 + 2 * u32::try_from(i)?)?;
    }
    set_caller(&world, "sess-a");

    let context = session_start(&world.deps(), MAIN.as_ref(), &hint())?;

    let intro = context.intro.ok_or("an intro is missing")?;
    let lines: Vec<&str> = intro.lines().collect();
    assert_eq!(lines.len(), 5, "{intro}");
    assert!(lines[0].contains("Services: svc00, svc01,"), "{intro}");
    assert!(lines[0].ends_with("svc29."), "{intro}");
    assert!(lines[4].contains("Tell each subagent"), "{intro}");
    let instances = context.instances.ok_or("running instances give a block")?;
    let lines: Vec<&str> = instances.lines().collect();
    assert_eq!(lines[0], "[timeshare] Shared dev servers for this project:");
    assert_eq!(
        lines.len(),
        15,
        "the instance block keeps its cap: {instances}"
    );
    assert!(lines[14].contains("more (timeshare ls)"), "{instances}");
    Ok(())
}

#[test]
fn subagent_start_gives_intro_and_instances_without_a_session_record() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut web = running(&world, "web", MAIN, 100)?;
    claim(&world, &mut web)?;
    set_caller(&world, "sess-a");
    let sessions = world.store().sessions()?;

    let context = subagent_start(&world.deps(), MAIN.as_ref(), &hint())?;

    let intro = context.intro.ok_or("the intro is missing")?;
    assert_eq!(intro.lines().count(), 4, "{intro}");
    assert!(!intro.contains("Tell each subagent"), "{intro}");
    let instances = context.instances.ok_or("the instance block is missing")?;
    assert!(
        instances.starts_with("[timeshare] Shared dev servers for this project:\n"),
        "{instances}"
    );
    assert!(
        instances.contains("timeshare: web running at"),
        "{instances}"
    );
    assert_eq!(world.store().sessions()?, sessions);
    Ok(())
}

#[test]
fn subagent_start_registers_no_session_and_runs_no_sweep() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let gone = running(&world, "web", MAIN, 100)?;
    world.processes().kill(100);
    world.processes().kill(101);
    world.processes().empty_group(101);
    set_caller(&world, "sess-a");

    subagent_start(&world.deps(), MAIN.as_ref(), &hint())?;

    assert_eq!(world.store().sessions()?, Vec::<Session>::new());
    assert!(stored_opt(&world, &gone)?.is_some(), "no sweep ran");
    Ok(())
}

#[test]
fn subagent_start_outside_a_project_is_empty() -> TestResult {
    let world = world(&[svc("web")], &[]);
    set_caller(&world, "sess-a");

    let context = subagent_start(&world.deps(), "/elsewhere".as_ref(), &hint());

    assert_eq!(context, Ok(StartContext::default()));
    assert_eq!(world.store().sessions()?, Vec::<Session>::new());
    Ok(())
}

#[test]
fn subagent_start_with_a_broken_config_is_empty_even_without_git() {
    let world = world(&[svc("web")], &[]);
    world.config().set_error(
        MAIN,
        ConfigError {
            file: None,
            key: None,
            message: "broken".into(),
        },
    );
    world
        .git()
        .set_error(MAIN, GitError::NotInstalled(MAIN.into()));
    set_caller(&world, "sess-a");

    assert_eq!(
        subagent_start(&world.deps(), MAIN.as_ref(), &hint()),
        Ok(StartContext::default())
    );
}

#[test]
fn session_start_with_a_broken_config_and_no_git_says_so_in_the_intro() -> TestResult {
    let world = world(&[svc("web")], &[]);
    world.config().set_error(
        MAIN,
        ConfigError {
            file: None,
            key: None,
            message: "broken".into(),
        },
    );
    world
        .git()
        .set_error(MAIN, GitError::NotInstalled(MAIN.into()));
    set_caller(&world, "sess-a");

    let context = session_start(&world.deps(), MAIN.as_ref(), &hint())?;

    let intro = context.intro.ok_or("no notice")?;
    assert!(intro.starts_with("[timeshare] "), "{intro}");
    assert!(intro.contains("was not found on PATH"), "{intro}");
    assert_eq!(context.instances, None);
    Ok(())
}

/// The cap that `hook.rs` puts on the instance block, in chars.
const INSTANCE_BLOCK_CAP: usize = 2000;
/// What Claude Code accepts as `additionalContext`, in chars.
const CONTEXT_LIMIT: usize = 10_000;

#[test]
fn the_start_context_of_a_big_project_fits_the_claude_code_limit() -> TestResult {
    let services: Vec<_> = (0..40).map(|i| svc(&format!("service-{i:02}"))).collect();
    let world = world(&services, &[]);
    for i in 0..40 {
        let mut inst = running(&world, &format!("service-{i:02}"), MAIN, 100 + 2 * i)?;
        hold(&world, &mut inst, "sess-a", HolderKind::Agent)?;
    }
    set_caller(&world, "sess-a");

    let context = session_start(&world.deps(), MAIN.as_ref(), &hint())?;

    let intro = context.intro.ok_or("no intro")?.chars().count();
    let instances = context.instances.ok_or("no instance block")?;
    assert_eq!(
        instances.lines().count(),
        15,
        "the block is full, with its `more` line"
    );
    // The intro is never cut, the instance block is cut to its cap, and one newline joins them.
    let joined = intro + 1 + instances.chars().count().min(INSTANCE_BLOCK_CAP);
    assert!(joined < CONTEXT_LIMIT, "{joined} chars (intro {intro})");
    Ok(())
}

#[test]
fn session_start_runs_the_sweep() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let gone = running(&world, "web", MAIN, 100)?;
    world.processes().kill(100);
    world.processes().kill(101);
    world.processes().empty_group(101);
    set_caller(&world, "sess-a");

    session_start(&world.deps(), MAIN.as_ref(), &hint())?;

    assert_eq!(stored_opt(&world, &gone)?, None);
    Ok(())
}

#[test]
fn session_start_ignores_a_sweep_error() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut orphan = running(&world, "web", MAIN, 100)?;
    claim(&world, &mut orphan)?;
    world.processes().kill(100);
    world.processes().kill(101);
    world.processes().keep_group(101);
    set_caller(&world, "sess-a");
    // The sweep writes the orphan stamp, and that write fails.
    world
        .store()
        .fail_next_put_instance(StoreError::Io("disk".into()));

    let context = session_start(&world.deps(), MAIN.as_ref(), &hint())?;

    assert!(context.instances.is_some(), "the list still runs");
    session(&world)?;
    Ok(())
}

#[test]
fn session_start_without_config_still_registers() -> TestResult {
    let world = world(&[svc("web")], &[]);
    set_caller(&world, "sess-a");

    let block = session_start(&world.deps(), "/elsewhere".as_ref(), &hint());

    assert_eq!(block, Ok(StartContext::default()));
    assert_eq!(session(&world)?.session_id, SessionId("sess-a".into()));
    Ok(())
}

#[test]
fn session_start_with_a_broken_config_still_registers() -> TestResult {
    let world = world(&[svc("web")], &[]);
    world.config().set_error(
        MAIN,
        ConfigError {
            file: None,
            key: None,
            message: "broken".into(),
        },
    );
    set_caller(&world, "sess-a");

    assert_eq!(
        session_start(&world.deps(), MAIN.as_ref(), &hint()),
        Ok(StartContext::default())
    );
    session(&world)?;
    Ok(())
}

#[test]
fn session_end_clear_keeps_claims() -> TestResult {
    let world = world(&[svc("web")], &[]);
    put_session(
        &world,
        "s-1",
        Activity::Active {
            since: Timestamp(0),
        },
    )?;
    let mut web = running(&world, "web", MAIN, 100)?;
    claim(&world, &mut web)?;
    let before = stored_opt(&world, &web)?.ok_or("the instance is not stored")?;
    world.clock().advance(MIN);
    world.store().require_project_lock(world.lock());

    session_end(&world.deps(), &hint(), EndReason::Clear)?;

    assert_eq!(
        stored_opt(&world, &web)?.ok_or("the instance is not stored")?,
        before
    );
    assert_eq!(
        world.events().all(),
        Vec::<timeshare_domain::event::Event>::new()
    );
    assert_eq!(
        session(&world)?.activity,
        Activity::Idle {
            since: world.deps().clock.now()
        }
    );
    Ok(())
}

#[test]
fn session_end_other_leaves_all() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    put_session(
        &world,
        "s-1",
        Activity::Active {
            since: Timestamp(0),
        },
    )?;
    let mut web = running(&world, "web", MAIN, 100)?;
    claim(&world, &mut web)?;
    let mut api = running(&world, "api", MAIN, 200)?;
    claim(&world, &mut api)?;
    world.store().require_project_lock(world.lock());

    session_end(&world.deps(), &hint(), EndReason::Other)?;

    for inst in [&web, &api] {
        let after = stored_opt(&world, inst)?.ok_or("the instance is not stored")?;
        assert!(after.holders.is_empty(), "{}", inst.id.0);
        assert_eq!(after.state, InstanceState::Ready, "it never stops anything");
        assert_eq!(world.store().pending_request(&inst.id), None);
    }
    let left = world
        .events()
        .all()
        .into_iter()
        .filter(|e| e.kind == EventKind::HolderLeft)
        .count();
    assert_eq!(left, 2);
    assert_eq!(
        (world.processes().terminated(), world.processes().killed()),
        (vec![], vec![])
    );
    Ok(())
}

#[test]
fn session_end_without_session_creates_nothing() -> TestResult {
    let world = world(&[svc("web")], &[]);
    set_caller(&world, "s-1");
    world.store().require_project_lock(world.lock());
    let deps = world.deps();

    for reason in [EndReason::Clear, EndReason::Other] {
        session_end(&deps, &hint(), reason)?;
    }

    assert_eq!(world.store().sessions()?, Vec::<Session>::new());
    assert_eq!(world.store().session_puts(), 0);
    Ok(())
}

#[test]
fn hooks_without_identity_do_nothing_and_never_fail() -> TestResult {
    let world = world(&[svc("web")], &[]);
    world
        .sessions()
        .set_caller(Err(IdentityError::NotFound("no session".into())));
    let deps = world.deps();

    assert_eq!(
        record_activity(&deps, &hint(), ActivityKind::Active, None),
        Ok(None)
    );
    assert_eq!(
        record_activity(&deps, &hint(), ActivityKind::Idle, None),
        Ok(None)
    );
    assert_eq!(
        session_start(&deps, MAIN.as_ref(), &hint()),
        Ok(StartContext::default())
    );
    assert_eq!(session_end(&deps, &hint(), EndReason::Clear), Ok(()));
    assert_eq!(session_end(&deps, &hint(), EndReason::Other), Ok(()));

    assert_eq!(world.store().sessions()?, Vec::<Session>::new());
    Ok(())
}

#[test]
fn active_within_5_s_of_the_last_touch_writes_nothing() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let deps = world.deps();
    put_session(
        &world,
        "s-1",
        Activity::Active {
            since: deps.clock.now(),
        },
    )?;
    let puts = world.store().session_puts();

    world.clock().advance(Duration::from_secs(4));
    record_activity(&deps, &hint(), ActivityKind::Active, None)?;
    assert_eq!(world.store().session_puts(), puts, "fresh: no write");

    world.clock().advance(Duration::from_secs(1));
    let at = deps.clock.now();
    record_activity(&deps, &hint(), ActivityKind::Active, None)?;
    assert_eq!(world.store().session_puts(), puts + 1, "5 s old: renewed");
    assert_eq!(session(&world)?.last_command_at, at);

    // A new id from the hook is written at once.
    set_caller(&world, "s-2");
    world.clock().advance(Duration::from_secs(1));
    record_activity(&deps, &hint(), ActivityKind::Active, None)?;
    assert_eq!(world.store().session_puts(), puts + 2);
    assert_eq!(session(&world)?.session_id.0, "s-2");

    // Idle is always recorded.
    record_activity(&deps, &hint(), ActivityKind::Idle, None)?;
    assert_eq!(world.store().session_puts(), puts + 3);
    Ok(())
}
