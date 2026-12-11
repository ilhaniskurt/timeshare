#![cfg(feature = "testing")]
//! `ls` and the `SessionStart` context block.

mod common;

use common::{MAIN, WT, grant, hold, project, running, running_variant, svc, with_variant, world};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use timeshare_app::config::VariantService;
use timeshare_app::error::AppError;
use timeshare_app::ports::git::CheckoutInfo;
use timeshare_app::ports::port_probe::ListenerInfo;
use timeshare_app::ports::session::{CallerHint, CallerIdentity, IdSourceKind, IdentityError};
use timeshare_app::ports::store::StateStore;
use timeshare_app::testing::{self, FakeSessions, TestResult, World, expect_err};
use timeshare_app::usecases::list::{
    Audience, ListReport, ListRequest, context_block, intro_block, list,
};
use timeshare_domain::claim::{Claim, Note};
use timeshare_domain::fingerprint::{Fingerprint, ReloadMode};
use timeshare_domain::ids::{CapabilityName, InstanceId, ProjectId, ServiceName, SessionId};
use timeshare_domain::instance::{Blocker, Hold, Instance, InstanceState};
use timeshare_domain::session::{Activity, HolderKind, Session, SessionKey};
use timeshare_domain::time::Timestamp;

fn request(cwd: &str) -> ListRequest {
    ListRequest {
        cwd: cwd.into(),
        mine: false,
        all_projects: false,
        context: false,
        hint: CallerHint::default(),
    }
}

fn cap(name: &str) -> CapabilityName {
    CapabilityName(name.into())
}

/// Sets the note on the claim of `id` (a holder made by the `hold` fixture).
#[track_caller]
fn annotate(world: &World, inst: &mut Instance, id: &str, text: &str) -> TestResult {
    let key = SessionKey::Id(SessionId(id.into()));
    let claim = inst
        .holders
        .iter_mut()
        .find(|c| c.session == key)
        .ok_or("no claim of the session")?;
    claim.note = Some(Note::new(text)?);
    world.store().put_instance(inst)?;
    Ok(())
}

#[track_caller]
fn block_lines(report: &ListReport) -> TestResult<Vec<String>> {
    let block = context_block(report).ok_or("a block")?;
    Ok(block.lines().map(str::to_owned).collect())
}

#[test]
fn ls_shows_fields_and_holder_notes() -> TestResult {
    let world = world(&[svc("web")], &[("db", 2)]);
    let mut inst = running(&world, "web", MAIN, 1000)?;
    hold(&world, &mut inst, "sess-test", HolderKind::Agent)?;
    hold(&world, &mut inst, "s-ab12", HolderKind::Agent)?;
    annotate(&world, &mut inst, "s-ab12", "editing map SSE")?;
    grant(&world, &mut inst, "db")?;
    world.clock().advance(Duration::from_secs(90));

    let report = list(&world.deps(), &request(MAIN))?;

    assert_eq!(report.instances.len(), 1);
    let view = &report.instances[0];
    assert_eq!(view.instance.id, inst.id);
    assert_eq!(view.uptime, Duration::from_secs(90));
    assert_eq!(view.free_slots, BTreeMap::from([(cap("db"), 1)]));
    assert_eq!(view.lingering_left, None);
    assert_eq!(view.human_time_left, None);
    let lines: Vec<_> = view
        .holders
        .iter()
        .map(|h| (h.label.as_str(), h.note.as_deref(), h.is_caller))
        .collect();
    assert_eq!(
        lines,
        vec![
            ("sess-test", None, true),
            ("s-ab12", Some("editing map SSE"), false)
        ]
    );
    assert_eq!(report.foreign, Vec::<(u16, ListenerInfo)>::new());
    assert_eq!(report.warnings, Vec::<String>::new());
    Ok(())
}

#[test]
fn ls_lists_the_caller_first_then_the_others_in_stored_order() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 1000)?;
    hold(&world, &mut inst, "s-ab12", HolderKind::Agent)?;
    hold(&world, &mut inst, "s-cd34", HolderKind::Agent)?;
    hold(&world, &mut inst, "sess-test", HolderKind::Agent)?;

    let report = list(&world.deps(), &request(MAIN))?;

    let lines: Vec<_> = report.instances[0]
        .holders
        .iter()
        .map(|h| (h.label.as_str(), h.is_caller))
        .collect();
    assert_eq!(
        lines,
        vec![("sess-test", true), ("s-ab12", false), ("s-cd34", false)]
    );
    Ok(())
}

#[test]
fn ls_shows_linger_time_left() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 1000)?;
    inst.linger_since = Some(world.deps().clock.now());
    world.store().put_instance(&inst)?;
    world.clock().advance(Duration::from_secs(100));

    let report = list(&world.deps(), &request(MAIN))?;

    assert_eq!(
        report.instances[0].lingering_left,
        Some(Duration::from_secs(500))
    );
    Ok(())
}

#[test]
fn ls_mine_filters() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    let mut web = running(&world, "web", MAIN, 1000)?;
    hold(&world, &mut web, "sess-test", HolderKind::Agent)?;
    let mut api = running(&world, "api", MAIN, 1010)?;
    hold(&world, &mut api, "someone", HolderKind::Agent)?;
    world.clock().advance(Duration::from_secs(60));

    let all = list(&world.deps(), &request(MAIN))?;
    let mut mine_req = request(MAIN);
    mine_req.mine = true;
    let mine = list(&world.deps(), &mine_req)?;

    assert_eq!(all.instances.len(), 2);
    let ids: Vec<_> = mine
        .instances
        .iter()
        .map(|v| v.instance.id.clone())
        .collect();
    assert_eq!(ids, vec![web.id.clone()]);
    // `ls --mine` renews the caller's session.
    let session = world
        .store()
        .session(&FakeSessions::default_caller().key())?
        .ok_or("no stored session")?;
    assert_eq!(session.last_command_at, world.deps().clock.now());
    Ok(())
}

#[test]
fn ls_plain_writes_no_session() -> TestResult {
    let world = world(&[svc("web")], &[]);
    running(&world, "web", MAIN, 1000)?;

    let puts = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&puts);
    world.store().on_put_instance(Box::new(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
    }));
    world.store().require_project_lock(world.lock());

    list(&world.deps(), &request(MAIN))?;

    assert_eq!(world.store().sessions()?, Vec::<Session>::new());
    assert_eq!(puts.load(Ordering::SeqCst), 0);
    assert_eq!(world.lock().project_count(&project()), 0);

    // `--mine` renews the session only: no instance write, no project lock.
    let mut mine = request(MAIN);
    mine.mine = true;
    list(&world.deps(), &mine)?;
    assert_eq!(world.store().sessions()?.len(), 1);
    assert_eq!(puts.load(Ordering::SeqCst), 0);
    assert_eq!(world.lock().project_count(&project()), 0);
    Ok(())
}

#[test]
fn ls_mine_without_identity_fails_and_writes_nothing() -> TestResult {
    let world = world(&[svc("web")], &[]);
    running(&world, "web", MAIN, 1000)?;
    world
        .sessions()
        .set_caller(Err(IdentityError::NotFound("none".into())));
    let mut mine = request(MAIN);
    mine.mine = true;

    let err = expect_err(list(&world.deps(), &mine))?;

    assert!(matches!(err, AppError::NoIdentity(_)));
    assert_eq!(world.store().sessions()?, Vec::<Session>::new());
    Ok(())
}

#[test]
fn ls_warns_when_a_checkout_cannot_be_fingerprinted() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 1000)?;
    inst.reload = ReloadMode::NoReload;
    world.store().put_instance(&inst)?;
    world.fingerprinter().fail(MAIN);

    let report = list(&world.deps(), &request(MAIN))?;

    assert_eq!(
        report.warnings,
        vec!["could not fingerprint web in /w/main: cannot read /w/main".to_owned()]
    );
    assert_eq!(report.instances[0].stale, None);
    assert_eq!(report.instances[0].fingerprint_now, None);
    Ok(())
}

#[test]
fn session_start_request_skips_fingerprints() {
    let req = ListRequest::session_start(MAIN.into(), CallerHint::default());
    assert!(req.context && !req.mine && !req.all_projects);
}

#[test]
fn context_counts_parked_holders() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 1000)?;
    let now = world.deps().clock.now();
    let anchor = common::identity(3000);
    world.processes().add_live(anchor.clone());
    let key = SessionKey::Anchor {
        pid: anchor.pid,
        start_ticks: anchor.start_ticks,
        boot_id: anchor.boot_id.clone(),
    };
    world.store().put_session(&Session {
        session_id: SessionId("s-parked".into()),
        label: "s-parked".into(),
        anchor: Some(anchor),
        activity: Activity::Idle {
            since: Timestamp(now.0 - 31 * 60 * 1000),
        },
        ..testing::session(key.clone(), now)
    })?;
    inst.holders.push(Claim {
        session: key,
        since: now,
        note: None,
        mismatch: None,
        event_cursor: 0,
        rss_at_join: None,
    });
    world.store().put_instance(&inst)?;

    let report = list(&world.deps(), &request(MAIN))?;

    assert_eq!(
        block_lines(&report)?[1],
        "timeshare: web running at http://localhost:20000 (ready, no live holders (1 parked)). Join with: timeshare up web"
    );
    Ok(())
}

fn changed_print() -> Fingerprint {
    Fingerprint {
        full: "changed".into(),
        groups: BTreeMap::from([("other".into(), "changed".into())]),
    }
}

#[test]
fn ls_marks_stale_noreload() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 1000)?;
    inst.reload = ReloadMode::NoReload;
    world.store().put_instance(&inst)?;
    world.fingerprinter().set(MAIN, changed_print());

    let report = list(&world.deps(), &request(MAIN))?;
    let view = &report.instances[0];
    assert_eq!(view.stale, Some(vec!["other".to_owned()]));
    assert_eq!(view.fingerprint_now, Some(changed_print()));

    // The SessionStart hook skips the fingerprints.
    let mut ctx = request(MAIN);
    ctx.context = true;
    let report = list(&world.deps(), &ctx)?;
    assert_eq!(report.instances[0].stale, None);
    assert_eq!(report.instances[0].fingerprint_now, None);
    Ok(())
}

#[test]
fn ls_watch_instance_is_never_stale() -> TestResult {
    let world = world(&[svc("web")], &[]);
    running(&world, "web", MAIN, 1000)?;
    world.fingerprinter().set(MAIN, changed_print());

    let report = list(&world.deps(), &request(MAIN))?;

    assert_eq!(report.instances[0].stale, None);
    assert_eq!(report.instances[0].fingerprint_now, None);
    Ok(())
}

fn listener() -> ListenerInfo {
    ListenerInfo {
        pid: Some(42),
        cmd: Some("node server.js".into()),
    }
}

#[test]
fn ls_reports_foreign_listener() -> TestResult {
    let mut web = svc("web");
    web.preferred_port = Some(7078);
    let mut api = svc("api");
    api.preferred_port = Some(7079);
    let world = world(&[web, api], &[]);
    world.ports().set_listener(7078, Some(listener()));
    world.ports().set_listener(7079, Some(listener()));
    // `api` owns 7079, so that listener is not foreign.
    let mut inst = running(&world, "api", MAIN, 1000)?;
    inst.port = 7079;
    world.store().put_instance(&inst)?;

    let report = list(&world.deps(), &request(MAIN))?;

    assert_eq!(report.foreign, vec![(7078, listener())]);
    Ok(())
}

/// An instance of another project, also named `demo`, started in `/o/main`.
#[track_caller]
fn other_demo(world: &World, cap_on: Option<&str>) -> TestResult<Instance> {
    world.git().set(
        "/o/main",
        CheckoutInfo {
            root: "/o/main".into(),
            common_dir: Some("/o/main/.git".into()),
            is_primary: true,
            branch: None,
            head: None,
            dirty: false,
        },
    );
    let mut inst = running(world, "web", "/o/main", 2000)?;
    // `running` stored it under this project; move it to the other one.
    world.store().delete_instance(&inst.id)?;
    inst.key.project = ProjectId::derive("demo", "/o/main/.git".as_ref());
    inst.id = inst.key.id();
    match cap_on {
        Some(c) => grant(world, &mut inst, c)?,
        None => world.store().put_instance(&inst)?,
    }
    Ok(inst)
}

const WARNING: &str =
    "another project named 'demo' (/o/main/.git) has live instances using capability db";

#[test]
fn ls_warns_same_name_project_sharing_capability() -> TestResult {
    let world = world(&[svc("web")], &[("db", 1)]);
    other_demo(&world, Some("db"))?;

    let report = list(&world.deps(), &request(MAIN))?;

    assert_eq!(report.warnings, vec![WARNING.to_owned()]);
    Ok(())
}

#[test]
fn ls_does_not_warn_for_a_capability_the_project_does_not_declare() -> TestResult {
    let world = world(&[svc("web")], &[("db", 1)]);
    other_demo(&world, Some("queue"))?;

    let report = list(&world.deps(), &request(MAIN))?;

    assert_eq!(report.warnings, Vec::<String>::new());
    Ok(())
}

#[test]
fn ls_outside_a_project_is_empty_and_all_projects_lists_everything() -> TestResult {
    let world = world(&[svc("web")], &[]);
    running(&world, "web", MAIN, 1000)?;
    other_demo(&world, None)?;

    let none = list(&world.deps(), &request("/nowhere"))?;
    assert!(none.instances.is_empty() && none.foreign.is_empty() && none.warnings.is_empty());

    let mut every = request("/nowhere");
    every.all_projects = true;
    assert_eq!(list(&world.deps(), &every)?.instances.len(), 2);

    // The default is the cwd's project only.
    let own = list(&world.deps(), &request(WT))?;
    assert_eq!(own.instances.len(), 1);
    assert_eq!(own.instances[0].instance.key.project, project());
    Ok(())
}

fn human_caller() -> CallerIdentity {
    CallerIdentity {
        session_id: SessionId("user:1000:pts/1".into()),
        label: "me".into(),
        kind: HolderKind::Human,
        anchor: None,
        source: IdSourceKind::Human,
    }
}

#[test]
fn context_text_exact() -> TestResult {
    let world = world(&[svc("api"), svc("web")], &[]);
    let mut api = running(&world, "api", MAIN, 1000)?;
    api.url = "https://localhost:7078".into();
    hold(&world, &mut api, "s-ab12", HolderKind::Agent)?;
    hold(&world, &mut api, "s-cd34", HolderKind::Agent)?;
    annotate(&world, &mut api, "s-ab12", "editing map SSE")?;

    // `web` is held by the caller alone, a human, whose last command was 40 minutes ago.
    world.sessions().set_caller(Ok(human_caller()));
    let mut web = running(&world, "web", MAIN, 1010)?;
    web.url = "http://localhost:3000".into();
    let human = SessionKey::Human { uid: 1000 };
    let last = Timestamp(world.deps().clock.now().0 - 40 * 60 * 1000);
    world.store().put_session(&Session {
        session_id: SessionId("user:1000:pts/1".into()),
        label: "me".into(),
        ..testing::session(human.clone(), last)
    })?;
    web.holders.push(Claim {
        session: human,
        since: last,
        note: None,
        mismatch: None,
        event_cursor: 0,
        rss_at_join: None,
    });
    world.store().put_instance(&web)?;

    let report = list(&world.deps(), &request(MAIN))?;

    assert_eq!(
        block_lines(&report)?,
        vec![
            "[timeshare] Shared dev servers for this project:",
            "timeshare: api running at https://localhost:7078 (ready, held by 2 sessions: s-ab12 \"editing map SSE\", s-cd34). Join with: timeshare up api",
            "timeshare: web running at http://localhost:3000 (ready, held by you (human, 11h 20m left)). Join with: timeshare up web",
        ]
    );
    Ok(())
}

#[test]
fn context_marks_the_caller_as_you() -> TestResult {
    let world = world(&[svc("api")], &[]);
    let mut api = running(&world, "api", MAIN, 1000)?;
    api.url = "https://localhost:7078".into();
    hold(&world, &mut api, "s-ab12", HolderKind::Agent)?;
    hold(&world, &mut api, "sess-test", HolderKind::Agent)?;
    annotate(&world, &mut api, "s-ab12", "editing map SSE")?;

    let report = list(&world.deps(), &request(MAIN))?;

    assert_eq!(
        block_lines(&report)?[1],
        "timeshare: api running at https://localhost:7078 (ready, held by 2 sessions: you, s-ab12 \"editing map SSE\"). Join with: timeshare up api"
    );
    Ok(())
}

#[test]
fn context_lists_foreign_listeners_and_warnings() -> TestResult {
    let mut web = svc("web");
    web.preferred_port = Some(7078);
    let world = world(&[web], &[("db", 1)]);
    world.ports().set_listener(7078, Some(listener()));
    other_demo(&world, Some("db"))?;

    let report = list(&world.deps(), &request(MAIN))?;

    assert_eq!(
        block_lines(&report)?,
        vec![
            "[timeshare] Shared dev servers for this project:".to_owned(),
            format!("[timeshare] warning: {WARNING}"),
            "[timeshare] port 7078 is in use by node server.js (pid 42), not by timeshare"
                .to_owned(),
        ]
    );
    Ok(())
}

#[test]
fn context_is_cut_to_15_lines() -> TestResult {
    let names: Vec<String> = (0..20).map(|i| format!("svc{i:02}")).collect();
    let services: Vec<_> = names.iter().map(|n| svc(n)).collect();
    let world = world(&services, &[("db", 1)]);
    other_demo(&world, Some("db"))?;
    for (i, name) in names.iter().enumerate() {
        running(&world, name, MAIN, 1000 + 2 * u32::try_from(i)?)?;
    }

    let lines = block_lines(&list(&world.deps(), &request(MAIN))?)?;

    assert_eq!(lines.len(), 15);
    assert!(lines[0].starts_with("[timeshare]"));
    // A warning is kept; instance lines are cut first.
    assert_eq!(lines[1], format!("[timeshare] warning: {WARNING}"));
    assert!(lines[2].contains("svc00"));
    assert_eq!(lines[14], "[timeshare] … 8 more (timeshare ls)");
    Ok(())
}

#[test]
fn context_none_when_empty() -> TestResult {
    let world = world(&[svc("web")], &[]);

    let report = list(&world.deps(), &request(MAIN))?;

    assert_eq!(context_block(&report), None);
    Ok(())
}

#[test]
fn ls_and_context_warn_about_a_possible_orphan_group() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 1000)?;
    inst.child_pgid = Some(1001);
    inst.orphan_since = Some(world.deps().clock.now());
    world.store().put_instance(&inst)?;
    let warning = format!("possible orphan group 1001 (instance {})", inst.id.0);

    let report = list(&world.deps(), &request(MAIN))?;
    assert_eq!(report.warnings, vec![warning.clone()]);

    let req = ListRequest::session_start(MAIN.into(), CallerHint::default());
    let report = list(&world.deps(), &req)?;
    assert_eq!(
        block_lines(&report)?[1],
        format!("[timeshare] warning: {warning}")
    );
    Ok(())
}

#[test]
fn the_intro_of_a_subagent_lacks_the_line_about_subagents() -> TestResult {
    let world = world(&[svc("web"), svc("api")], &[]);
    let deps = world.deps();
    let loaded = deps
        .config
        .load(MAIN.as_ref(), &deps.runtimes)?
        .ok_or("no config")?;

    let main = intro_block(&loaded.config, Audience::Main).ok_or("no main intro")?;
    let subagent = intro_block(&loaded.config, Audience::Subagent).ok_or("no subagent intro")?;

    assert_eq!(
        subagent.lines().collect::<Vec<_>>(),
        [
            "[timeshare] This project's dev servers run through timeshare. Services: api, web.",
            "[timeshare] To use one: MCP tool `up` or `timeshare up <service>`. It returns the URL. Do not start a service directly.",
            "[timeshare] For a separate instance with other settings (for example a test database): `up <service> --variant NAME --env KEY=VALUE` makes one.",
            "[timeshare] When you have finished: `leave`. To free the port immediately: `leave` with now.",
        ]
    );
    assert_eq!(
        main.lines().take(4).collect::<Vec<_>>(),
        subagent.lines().collect::<Vec<_>>()
    );
    assert!(main.contains("Tell each subagent"), "{main}");
    assert!(!subagent.contains("Tell each subagent"), "{subagent}");
    Ok(())
}

#[test]
fn ls_compares_a_variant_instance_with_the_launch_config_of_its_variant() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let settings = VariantService {
        args: vec!["--vflag".into()],
        ..VariantService::default()
    };
    with_variant(&world, "testdb", None, &[("web", settings.clone())])?;
    let mut inst = running_variant(&world, "web", MAIN, 1000, "testdb")?;
    inst.config_hash = Some(svc("web").in_variant(Some(&settings)).launch_hash());
    world.store().put_instance(&inst)?;

    let report = list(&world.deps(), &request(MAIN))?;
    assert_eq!(report.instances[0].stale, None);

    inst.config_hash = Some(svc("web").launch_hash());
    world.store().put_instance(&inst)?;
    let report = list(&world.deps(), &request(MAIN))?;
    assert_eq!(report.instances[0].stale, Some(vec!["config".to_owned()]));
    Ok(())
}

#[test]
fn the_context_line_of_a_variant_instance_names_the_variant() -> TestResult {
    let world = world(&[svc("web")], &[]);
    with_variant(&world, "testdb", None, &[])?;
    let mut inst = running_variant(&world, "web", MAIN, 1000, "testdb")?;
    inst.url = "http://localhost:3000".into();
    hold(&world, &mut inst, "s-ab12", HolderKind::Agent)?;
    world.store().put_instance(&inst)?;

    let report = list(&world.deps(), &request(MAIN))?;

    assert_eq!(
        block_lines(&report)?[1],
        "timeshare: web running at http://localhost:3000 (ready, variant testdb, held by 1 session: s-ab12). Join with: timeshare up web --variant testdb"
    );
    Ok(())
}

#[test]
fn a_held_instance_line_says_what_it_waits_for() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 1000)?;
    inst.url = "http://localhost:3000".into();
    inst.state = InstanceState::Starting;
    inst.readiness = None;
    let blocker = |service: &str| Blocker {
        instance: InstanceId(format!("demo.{service}.1.0")),
        generation: inst.generation.clone(),
        service: ServiceName(service.into()),
    };
    inst.hold = Some(Hold {
        waits_for: vec![blocker("api"), blocker("db")],
        until: Timestamp(9_000_000),
    });
    world.store().put_instance(&inst)?;

    let report = list(&world.deps(), &request(MAIN))?;

    assert_eq!(
        block_lines(&report)?[1],
        "timeshare: web running at http://localhost:3000 (starting (waiting for api, db), no holders). Join with: timeshare up web"
    );
    Ok(())
}

#[test]
fn a_stale_hold_of_a_ready_instance_adds_no_waiting_words() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 1000)?;
    inst.url = "http://localhost:3000".into();
    inst.state = InstanceState::Ready;
    inst.hold = Some(Hold {
        waits_for: vec![Blocker {
            instance: InstanceId("demo.api.1.0".into()),
            generation: inst.generation.clone(),
            service: ServiceName("api".into()),
        }],
        until: Timestamp(9_000_000),
    });
    world.store().put_instance(&inst)?;

    let report = list(&world.deps(), &request(MAIN))?;

    let line = block_lines(&report)?[1].clone();
    assert!(line.contains("(ready, no holders)"), "{line}");
    assert!(!line.contains("waiting"), "{line}");
    Ok(())
}

#[test]
fn a_held_instance_has_no_uptime_yet() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 1000)?;
    inst.state = InstanceState::Starting;
    inst.readiness = None;
    inst.hold = Some(Hold {
        waits_for: vec![Blocker {
            instance: InstanceId("demo.api.1.0".into()),
            generation: inst.generation.clone(),
            service: ServiceName("api".into()),
        }],
        until: Timestamp(9_000_000),
    });
    world.store().put_instance(&inst)?;
    world.clock().advance(Duration::from_secs(90));

    let report = list(&world.deps(), &request(MAIN))?;

    assert_eq!(report.instances[0].uptime, Duration::ZERO);
    Ok(())
}

#[test]
fn an_instance_without_a_dependency_says_so() -> TestResult {
    let world = world(&[svc("web")], &[]);
    let mut inst = running(&world, "web", MAIN, 1000)?;
    inst.url = "http://localhost:3000".into();
    inst.missing_deps = vec![ServiceName("api".into())];
    world.store().put_instance(&inst)?;

    let report = list(&world.deps(), &request(MAIN))?;

    assert_eq!(
        block_lines(&report)?[1],
        "timeshare: web (without api) running at http://localhost:3000 (ready, no holders). Join with: timeshare up web"
    );
    Ok(())
}

#[test]
fn the_context_line_of_a_variant_instance_after_the_worktree_part() -> TestResult {
    let world = world(&[svc("web")], &[]);
    with_variant(&world, "testdb", None, &[])?;
    let mut inst = running_variant(&world, "web", WT, 1000, "testdb")?;
    inst.worktree = true;
    inst.branch = Some("feat".into());
    inst.url = "http://localhost:3000".into();
    world.store().put_instance(&inst)?;

    let report = list(&world.deps(), &request(WT))?;

    let line = &block_lines(&report)?[1];
    assert!(
        line.contains("(ready, worktree feat, variant testdb, no holders)"),
        "{line}"
    );
    Ok(())
}

#[test]
fn ls_warns_when_the_variant_of_an_instance_left_the_config() -> TestResult {
    let world = world(&[svc("web")], &[]);
    running_variant(&world, "web", MAIN, 1000, "gone")?;

    let report = list(&world.deps(), &request(MAIN))?;

    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    let warning = &report.warnings[0];
    assert!(
        warning.contains("web") && warning.contains("variant 'gone'"),
        "{warning}"
    );
    assert!(warning.contains("timeshare.toml"), "{warning}");
    Ok(())
}

#[test]
fn ls_does_not_warn_for_a_variant_that_the_config_has() -> TestResult {
    let world = world(&[svc("web")], &[]);
    with_variant(&world, "testdb", None, &[])?;
    running_variant(&world, "web", MAIN, 1000, "testdb")?;

    let report = list(&world.deps(), &request(MAIN))?;

    assert_eq!(report.warnings, Vec::<String>::new());
    Ok(())
}

#[test]
fn the_intro_names_the_variants_of_the_config() -> TestResult {
    let world = world(&[svc("web")], &[]);
    with_variant(&world, "testdb", None, &[])?;
    with_variant(&world, "load", None, &[])?;
    let deps = world.deps();
    let loaded = deps
        .config
        .load(MAIN.as_ref(), &deps.runtimes)?
        .ok_or("no config")?;

    let intro = intro_block(&loaded.config, Audience::Subagent).ok_or("no intro")?;

    assert_eq!(
        intro.lines().collect::<Vec<_>>(),
        [
            "[timeshare] This project's dev servers run through timeshare. Services: web.",
            "[timeshare] To use one: MCP tool `up` or `timeshare up <service>`. It returns the URL. Do not start a service directly.",
            "[timeshare] For a separate instance with other settings (for example a test database): `up <service>` with variant. Variants: load, testdb.",
            "[timeshare] When you have finished: `leave`. To free the port immediately: `leave` with now.",
        ]
    );
    Ok(())
}
