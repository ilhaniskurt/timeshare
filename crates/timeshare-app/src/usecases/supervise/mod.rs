//! The per-instance supervisor as a synchronous step API.
//!
//! A driver owns the waits: it waits once on each new [`Supervisor::child`] handle and
//! reports that exit with [`Supervisor::on_child_exit`], calls [`Supervisor::on_request`]
//! when notified, and after each wake (at the latest after [`Supervisor::next_deadline`])
//! calls [`Supervisor::poll_readiness`] and [`Supervisor::on_tick`]. Both do nothing until
//! their own time is due. It stops on [`Next::Exit`]; when [`Supervisor::awaits_exit`],
//! it first waits a bounded time for the child's exit and passes it to
//! [`Supervisor::finish`].

mod pattern;
mod peers;

use crate::config::{ProjectConfig, ServiceConfig};
use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::fingerprint::InputSpec;
use crate::ports::lock::LockGuard;
use crate::ports::process::{ChildHandle, ExitInfo, ExitUsage};
use crate::ports::readiness::ProbeOnce;
use crate::ports::store::{StoreError, SupervisorRequest};
use crate::runtime::{ReadyCheck, StopSignal};
use crate::usecases::caller::{emit, record_left, stop_events};
use crate::usecases::claims_view::{has_live_holder, holders};
use crate::usecases::launch::{allocate_port, render_launch, service_in};
use crate::usecases::up_plan::input_spec;
use crate::usecases::{TAG, config_error};
use pattern::log_matches;
use peers::peers;
use std::time::Duration;
use timeshare_domain::capability::Grant;
use timeshare_domain::event::EventKind;
use timeshare_domain::fingerprint::Fingerprint;
use timeshare_domain::ids::{Generation, InstanceId, ProjectId};
use timeshare_domain::instance::{
    Instance, InstanceEvent, InstanceState, ReadinessOutcome, StopReason,
};
use timeshare_domain::lifetime::{LifetimeAction, lifetime_step};
use timeshare_domain::process::{ProcessIdentity, may_signal};
use timeshare_domain::session::{Liveness, SessionKey};
use timeshare_domain::start_order::blocker_done;
use timeshare_domain::telemetry::{Fact, ReadyFailure};
use timeshare_domain::time::Timestamp;

const READY_POLL: Duration = Duration::from_millis(250);
const TIMED_OUT_POLL: Duration = Duration::from_secs(5);
const GROUP_POLL: Duration = Duration::from_millis(100);
/// How long `end_child` waits for a `SIGKILLed` group to end.
const KILL_WAIT: Duration = Duration::from_secs(2);
const BAD_PORT_FOR: Duration = Duration::from_hours(1);
/// The port conflict scan reads at most this much of the log since launch.
const CONFLICT_SCAN: u64 = 64 * 1024;

/// What the driver does after a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    Continue,
    Exit,
}

/// The supervisor of one instance generation. Every state write happens under the
/// project lock, after the instance is read again and its generation checked.
pub struct Supervisor<'a> {
    deps: &'a Deps,
    id: InstanceId,
    project: ProjectId,
    generation: Generation,
    child: Option<ChildHandle>,
    /// The first signal of `end_child`, from the plan of the current child.
    stop_signal: StopSignal,
    retried_port: bool,
    launched: Option<Launched>,
    next_check: Timestamp,
    linger_until: Option<Timestamp>,
    pending: Option<Pending>,
    /// The resource use of the current child's reaped exit, for the `Stopped` fact.
    exit_usage: Option<ExitUsage>,
    /// A finished stop whose `Stopped` fact waits for the child's reaped exit. Set only
    /// with telemetry on; [`Supervisor::finish`] or the drop records it once.
    stopped: Option<StoppedFact>,
    /// The stored instance has a hold: no child is launched until `try_hold` ends it.
    held: bool,
    /// The log lines of the release are written.
    release_noted: bool,
    /// When the hold ended, for the cold start of a launch that follows it.
    released_at: Option<Timestamp>,
}

/// The parts of a `Stopped` fact known when the stop finishes.
struct StoppedFact {
    at: Timestamp,
    reason: StopReason,
    uptime_ms: u64,
}

/// The current launch: what readiness and the port retry need.
struct Launched {
    log_offset: u64,
    conflict_patterns: Vec<String>,
    inputs: InputSpec,
    check: ReadyCheck,
    deadline: Timestamp,
    watch: Watch,
    /// Where the cold start of this launch counts from.
    cold_from: Timestamp,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Watch {
    Pending,
    TimedOut { next_probe: Timestamp },
    Done,
}

/// A readiness probe that is due, from the current launch.
struct DueProbe {
    check: ReadyCheck,
    deadline: Timestamp,
    /// The deadline passed before and `TimedOut` is stored.
    timed_out: bool,
    cold_from: Timestamp,
}

/// A readiness outcome, with what was sampled outside the lock.
struct Probed {
    at: Timestamp,
    outcome: ReadinessOutcome,
    fingerprint: Option<Fingerprint>,
    cold_ms: u64,
    cold_cpu_ms: Option<u64>,
}

/// A step whose process group did not empty; the next tick tries it again.
#[derive(Clone, Copy)]
enum Pending {
    Stop,
    Relaunch,
}

impl<'a> Supervisor<'a> {
    /// Becomes the child subreaper, binds to the stored generation of `id`, records its own
    /// identity as the supervisor, and launches
    /// the child when the instance is Starting. A launch that cannot be rendered or
    /// spawned marks the instance Crashed; the supervisor still runs.
    pub fn boot(deps: &'a Deps, id: &InstanceId) -> Result<Self, AppError> {
        deps.spawner.become_subreaper()?;
        let gone = || AppError::NotFound(format!("instance {}", id.0));
        let first = deps.store.instance(id)?.ok_or_else(gone)?;
        let mut sup = Supervisor {
            deps,
            id: id.clone(),
            project: first.key.project.clone(),
            generation: first.generation,
            child: None,
            stop_signal: StopSignal::default(),
            retried_port: false,
            launched: None,
            next_check: deps.clock.now().plus(deps.settings.holder_check),
            linger_until: None,
            pending: None,
            exit_usage: None,
            stopped: None,
            held: false,
            release_noted: false,
            released_at: None,
        };
        let (_guard, mut inst) = sup.lock_own()?.ok_or_else(gone)?;
        // `up` records the supervisor only after the spawn returns. A record that names
        // this process before the child exists stays valid if `up` dies in between, so
        // the reaper never takes a healthy instance for one with a dead supervisor.
        if let Some(me) = deps.identity.own()
            && inst.supervisor.as_ref() != Some(&me)
        {
            inst.supervisor = Some(me);
            deps.store.put_instance(&inst)?;
        }
        sup.note_linger(&inst);
        sup.held = inst.hold.is_some();
        if inst.state == InstanceState::Starting && !sup.held {
            // `launch` stops a child it could not record and marks the instance Crashed,
            // so an error leaves no child behind.
            sup.launch(&mut inst)?;
        }
        Ok(sup)
    }

    /// The child of the latest launch. It stays set after the child exits, so that a
    /// later stop can still check its process group.
    pub fn child(&self) -> Option<&ChildHandle> {
        self.child.as_ref()
    }

    /// While the instance is held, checks its blockers instead and launches the child when
    /// they are done or the time limit of the hold is over. Else probes readiness once when
    /// a probe is due and records the outcome: Ready with
    /// `fingerprint_at_ready` on an answer; Listening or `TimedOut` at the deadline. After a
    /// `TimedOut` it probes every 5 s. A `TimedOut` with nothing listening retries once on a
    /// new port.
    pub fn poll_readiness(&mut self) -> Next {
        let r = self.try_poll_readiness();
        self.settle(r)
    }

    /// The exit of the current child. Starting or Ready → Crashed with the exit code, or
    /// a port retry when the log since launch shows a port conflict. Not restarted.
    pub fn on_child_exit(&mut self, e: ExitInfo) -> Next {
        let r = self.try_child_exit(e);
        self.settle(r)
    }

    /// Takes the pending request. A request for another generation is dropped.
    pub fn on_request(&mut self) -> Next {
        let r = self.try_request();
        self.settle(r)
    }

    /// The supervisor was told to end (SIGTERM, SIGINT, SIGHUP): writes a
    /// `Stop { Requested }` request for this generation and stores Stopping, as `stop`
    /// does. The driver then calls [`Supervisor::on_request`].
    pub fn request_stop(&mut self) -> Next {
        let r = self.try_request_stop();
        self.settle(r)
    }

    /// Rotates a large log. When due: retries an unfinished stop or relaunch, takes a
    /// pending request (its notify may be lost), removes released holders, and runs the
    /// linger rule. The linger ending stops the instance.
    pub fn on_tick(&mut self) -> Next {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a failed rotation is retried on the next tick"
        )]
        let _ = self.deps.logs.rotate_if_large(&self.id);
        let r = self.try_tick();
        self.settle(r)
    }

    /// Whether a finished stop waits for the current child's reaped exit to record its
    /// `Stopped` fact. Never true with telemetry off.
    pub fn awaits_exit(&self) -> bool {
        self.stopped.is_some()
    }

    /// Records the `Stopped` fact of a finished stop once, with the resource use of
    /// `exit` (the current child's reaped exit), else of an exit reaped earlier. Does
    /// nothing when no stop waits. Dropping the supervisor calls it with `None`.
    pub fn finish(&mut self, exit: Option<ExitInfo>) {
        let (Some(t), Some(s)) = (&self.deps.telemetry, self.stopped.take()) else {
            return;
        };
        let usage = exit.and_then(|e| e.usage).or(self.exit_usage);
        let fact = Fact::Stopped {
            reason: s.reason,
            uptime_ms: s.uptime_ms,
            cpu_ms: usage.map(|u| u.cpu_ms),
            peak_rss_bytes: usage.map(|u| u.max_rss_bytes),
        };
        t.record(s.at, Some(&self.project), &fact);
    }

    /// Time until the next step is due: the holder check, the linger end, the poll of the
    /// blockers of a hold (250 ms), and the readiness poll (250 ms before the deadline,
    /// 5 s after a `TimedOut`).
    pub fn next_deadline(&self) -> Duration {
        let now = self.deps.clock.now();
        let mut d = self.next_check.since(now);
        if self.held {
            d = d.min(READY_POLL);
        }
        if let Some(until) = self.linger_until {
            d = d.min(until.since(now));
        }
        match self.launched.as_ref().map(|l| l.watch) {
            Some(Watch::Pending) => d = d.min(READY_POLL),
            Some(Watch::TimedOut { next_probe }) => d = d.min(next_probe.since(now)),
            Some(Watch::Done) | None => {}
        }
        d
    }

    /// A failed step is logged; the supervisor keeps running and tries again later.
    fn settle(&self, r: Result<Next, AppError>) -> Next {
        r.unwrap_or_else(|e| {
            self.note(&format!("supervisor error: {e}"));
            Next::Continue
        })
    }

    /// Takes the project lock and reads the instance. `None` when it is gone or belongs
    /// to another generation; the lock is then released.
    fn lock_own(&self) -> Result<Option<(LockGuard, Instance)>, AppError> {
        let guard = self.deps.lock.project(&self.project)?;
        Ok(match self.deps.store.instance(&self.id)? {
            Some(inst) if inst.generation == self.generation => Some((guard, inst)),
            _ => None,
        })
    }

    /// The instance is no longer ours. Only our own child, when proven, gets the stop
    /// sequence. Adopted processes are our direct children, so they are ours by
    /// parentage and are killed in any case.
    fn abandon(&self) -> Next {
        match &self.child {
            Some(c) if may_signal(self.deps.identity.probe(&c.identity)) => {
                self.end_child();
            }
            _ => self.kill_adopted(),
        }
        Next::Exit
    }

    #[expect(
        clippy::let_underscore_must_use,
        reason = "a failed kill leaves the adopted processes as they are; the reap after it takes the ones that ended"
    )]
    fn kill_adopted(&self) {
        let _ = self.deps.signaller.kill_adopted();
        self.deps.spawner.reap_adopted();
    }

    /// The instance without the lock, for a step that writes nothing yet. `None` when it
    /// is gone or belongs to another generation.
    fn peek_own(&self) -> Result<Option<Instance>, AppError> {
        Ok(self
            .deps
            .store
            .instance(&self.id)?
            .filter(|i| i.generation == self.generation))
    }

    fn note_linger(&mut self, inst: &Instance) {
        self.linger_until = inst.linger_since.map(|since| since.plus(inst.linger));
    }

    /// The probe and the fingerprint run outside the project lock. The write re-reads
    /// the instance under the lock and checks the generation, the state (unchanged since the
    /// probe) and the port.
    fn try_poll_readiness(&mut self) -> Result<Next, AppError> {
        if self.held {
            return self.try_hold();
        }
        let now = self.deps.clock.now();
        let Some(due) = self.due_probe(now) else {
            return Ok(Next::Continue);
        };
        let Some(seen) = self.peek_own()? else {
            return Ok(match self.lock_own()? {
                None => self.abandon(),
                Some(_) => Next::Continue,
            });
        };
        if !waiting(&seen) {
            self.set_watch(Watch::Done);
            return Ok(Next::Continue);
        }
        let Some(outcome) = self.probe_outcome(&due, &seen, now) else {
            return Ok(Next::Continue);
        };
        if outcome == ReadinessOutcome::TimedOut
            && !self.retried_port
            && self.deps.ports.listener(seen.port).is_none()
        {
            return self.retry_port(seen.port);
        }
        let fingerprint = match outcome {
            ReadinessOutcome::TimedOut => None,
            ReadinessOutcome::Answered
            | ReadinessOutcome::Listening
            | ReadinessOutcome::Exited { .. } => self.fingerprint_now(&seen)?,
        };
        let cold_cpu_ms = match (&self.deps.telemetry, &self.child) {
            (Some(t), Some(c)) if is_ready(outcome) => {
                t.probe.sample_group(c.pgid).map(|u| u.cpu_ms)
            }
            _ => None,
        };
        let probed = Probed {
            at: now,
            outcome,
            fingerprint,
            cold_ms: now.0.saturating_sub(due.cold_from.0),
            cold_cpu_ms,
        };
        self.store_readiness(&seen, probed)
    }

    /// The probe that is due at `now`. `None` when no launch is watched or the next probe
    /// is not due yet.
    fn due_probe(&self, now: Timestamp) -> Option<DueProbe> {
        let l = self.launched.as_ref()?;
        let timed_out = match l.watch {
            Watch::Done => return None,
            Watch::TimedOut { next_probe } if now < next_probe => return None,
            Watch::TimedOut { .. } => true,
            Watch::Pending => false,
        };
        Some(DueProbe {
            check: l.check.clone(),
            deadline: l.deadline,
            timed_out,
            cold_from: l.cold_from,
        })
    }

    /// Probes once. `None` when there is no outcome to store: nothing answered and the
    /// deadline has not passed, or it passed before (`TimedOut` is stored already).
    fn probe_outcome(
        &mut self,
        due: &DueProbe,
        seen: &Instance,
        now: Timestamp,
    ) -> Option<ReadinessOutcome> {
        let probe = self
            .deps
            .readiness
            .probe(seen.port, &seen.scheme, &due.check);
        match probe {
            ProbeOnce::Answered => Some(ReadinessOutcome::Answered),
            _ if due.timed_out => {
                self.set_watch(Watch::TimedOut {
                    next_probe: now.plus(TIMED_OUT_POLL),
                });
                None
            }
            _ if now < due.deadline => None,
            ProbeOnce::Listening => Some(ReadinessOutcome::Listening),
            ProbeOnce::Nothing => Some(ReadinessOutcome::TimedOut),
        }
    }

    /// Stores the outcome under the lock, records it and emits `Ready`. `seen` is the
    /// instance as the probe saw it.
    fn store_readiness(&mut self, seen: &Instance, probed: Probed) -> Result<Next, AppError> {
        let Probed {
            at: now,
            outcome,
            fingerprint,
            cold_ms,
            cold_cpu_ms,
        } = probed;
        let Some((_guard, mut inst)) = self.lock_own()? else {
            return Ok(self.abandon());
        };
        // A changed state (a restart stored meanwhile) means the probe saw the old child.
        if !waiting(&inst) || inst.state != seen.state || inst.port != seen.port {
            return Ok(Next::Continue);
        }
        inst.apply(InstanceEvent::Readiness(outcome), now)?;
        if outcome != ReadinessOutcome::TimedOut {
            inst.fingerprint_at_ready = fingerprint;
        }
        if self.deps.telemetry.is_some() && is_ready(outcome) {
            inst.cold_ms = Some(cold_ms);
            inst.cold_cpu_ms = cold_cpu_ms;
        }
        self.deps.store.put_instance(&inst)?;
        if let Some(t) = &self.deps.telemetry {
            let fact = match outcome {
                ReadinessOutcome::Answered | ReadinessOutcome::Listening => Fact::Ready {
                    cold_ms,
                    cpu_ms: cold_cpu_ms,
                },
                ReadinessOutcome::TimedOut => Fact::ReadyFailed {
                    failure: ReadyFailure::TimedOut,
                },
                ReadinessOutcome::Exited { .. } => Fact::ReadyFailed {
                    failure: ReadyFailure::Exited,
                },
            };
            t.record(now, Some(&self.project), &fact);
        }
        // Only a stored outcome ends the watch; a failed write probes again.
        self.set_watch(match outcome {
            ReadinessOutcome::TimedOut => Watch::TimedOut {
                next_probe: now.plus(TIMED_OUT_POLL),
            },
            ReadinessOutcome::Answered
            | ReadinessOutcome::Listening
            | ReadinessOutcome::Exited { .. } => Watch::Done,
        });
        emit(self.deps, &inst, None, EventKind::Ready { outcome })?;
        Ok(Next::Continue)
    }

    /// Writes a tagged line into the instance's log.
    fn mark(&self, text: &str) -> Result<(), StoreError> {
        self.deps.logs.mark(&self.id, &format!("{TAG} {text}"))
    }

    /// Like [`Self::mark`], for a line about a failure that is handled in another way.
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the line reports a failure that the supervisor already handles; a log that cannot be written must not stop that"
    )]
    fn note(&self, text: &str) {
        let _ = self.mark(text);
    }

    /// The checkout's fingerprint for `fingerprint_at_ready`. A failure is logged and
    /// leaves it unset.
    fn fingerprint_now(&self, inst: &Instance) -> Result<Option<Fingerprint>, AppError> {
        let Some(l) = &self.launched else {
            return Ok(None);
        };
        match self
            .deps
            .fingerprinter
            .fingerprint(&inst.key.checkout, &l.inputs)
        {
            Ok(fp) => Ok(Some(fp)),
            Err(e) => {
                self.mark(&format!("cannot fingerprint: {e}"))?;
                Ok(None)
            }
        }
    }

    fn set_watch(&mut self, w: Watch) {
        if let Some(l) = &mut self.launched {
            l.watch = w;
        }
    }

    fn try_child_exit(&mut self, e: ExitInfo) -> Result<Next, AppError> {
        // A current child that still runs means the exit belongs to a replaced child.
        if let Some(c) = &self.child
            && may_signal(self.deps.identity.probe(&c.identity))
        {
            return Ok(Next::Continue);
        }
        self.exit_usage = e.usage;
        let Some((guard, mut inst)) = self.lock_own()? else {
            return Ok(self.abandon());
        };
        // A held instance has no child; an exit reported now is not about it.
        if inst.hold.is_some() {
            return Ok(Next::Continue);
        }
        match inst.state {
            InstanceState::Starting if !self.retried_port && self.port_conflict_logged()? => {
                drop(guard);
                self.retry_port(inst.port)
            }
            // No relaunch yet: this is the exit of the child being replaced, which the
            // domain expects (Restarting + ChildExited stays Restarting).
            InstanceState::Restarting if self.launched.is_none() => {
                inst.apply(
                    InstanceEvent::ChildExited { code: e.code },
                    self.deps.clock.now(),
                )?;
                Ok(Next::Continue)
            }
            InstanceState::Starting | InstanceState::Ready | InstanceState::Restarting => {
                self.crash(&mut inst, e.code)?;
                Ok(Next::Continue)
            }
            InstanceState::Stopping { .. }
            | InstanceState::Stopped { .. }
            | InstanceState::Crashed => Ok(Next::Continue),
        }
    }

    /// Whether the log since the current launch matches a port conflict pattern.
    fn port_conflict_logged(&self) -> Result<bool, AppError> {
        let Some(l) = &self.launched else {
            return Ok(false);
        };
        let end = self.deps.logs.end_offset(&self.id)?;
        let from = l.log_offset.max(end.saturating_sub(CONFLICT_SCAN));
        let (bytes, _) = self.deps.logs.read_from(&self.id, from)?;
        let text = String::from_utf8_lossy(&bytes);
        Ok(l.conflict_patterns.iter().any(|p| log_matches(p, &text)))
    }

    /// Marks the instance Crashed with `code` and emits `Crashed`. The caller holds the lock.
    fn crash(&mut self, inst: &mut Instance, code: Option<i32>) -> Result<(), AppError> {
        // While Starting or Restarting the new child ended or never ran. The domain's
        // Restarting + ChildExited is the expected exit of the replaced child.
        let ev = match inst.state {
            InstanceState::Starting | InstanceState::Restarting => {
                InstanceEvent::LaunchFailed { code }
            }
            InstanceState::Ready
            | InstanceState::Stopping { .. }
            | InstanceState::Stopped { .. }
            | InstanceState::Crashed => InstanceEvent::ChildExited { code },
        };
        let now = self.deps.clock.now();
        inst.apply(ev, now)?;
        self.deps.store.put_instance(inst)?;
        self.deps.record_at(&self.project, &[Fact::Crashed], now);
        emit(self.deps, inst, None, EventKind::Crashed { code })?;
        self.launched = None;
        Ok(())
    }

    /// The WSL bad-port retry: stops the child, marks `old` bad for an hour, and
    /// relaunches on a new port. Runs once per instance.
    fn retry_port(&mut self, old: u16) -> Result<Next, AppError> {
        self.retried_port = true;
        let emptied = self.end_child();
        let Some((_guard, mut inst)) = self.lock_own()? else {
            return Ok(self.abandon());
        };
        // A Stop or Restart stored while the child was stopping is handled by its request.
        if !waiting(&inst) {
            return Ok(Next::Continue);
        }
        if !emptied {
            self.mark_not_empty()?;
            self.crash(&mut inst, None)?;
            return Ok(Next::Continue);
        }
        let now = self.deps.clock.now();
        {
            // Lock order: project (held), then ports. The list is machine-global.
            let _ports = self.deps.lock.ports()?;
            self.deps.store.add_bad_port(old, now.plus(BAD_PORT_FOR))?;
        }
        let svc = match self.load(&inst) {
            Ok((_, svc)) => svc,
            Err(e) => {
                self.launch_failed(&mut inst, &format!("cannot render launch: {e}"))?;
                return Ok(Next::Continue);
            }
        };
        let (port, ports_lock) =
            match allocate_port(self.deps, &svc, inst.is_primary, now, &inst.key.project) {
                Ok(allocated) => allocated,
                Err(e) => {
                    self.launch_failed(&mut inst, &format!("cannot start: {e}"))?;
                    return Ok(Next::Continue);
                }
            };
        inst.move_to_port(port);
        self.deps.store.put_instance(&inst)?;
        drop(ports_lock);
        self.mark(&format!(
            "port {old} unusable (held outside WSL?), retrying on {port}"
        ))?;
        self.launch(&mut inst)?;
        Ok(Next::Continue)
    }

    fn try_request(&mut self) -> Result<Next, AppError> {
        let Some((guard, mut inst)) = self.lock_own()? else {
            return Ok(self.abandon());
        };
        let now = self.deps.clock.now();
        match self.deps.store.take_request(&self.id)? {
            Some(SupervisorRequest::Stop { generation, reason })
                if generation == self.generation =>
            {
                // A global eviction from another project only sends this request; a
                // session may have joined since it was planned. Own-project victims are
                // already Stopping, so joiners skip them.
                if reason == StopReason::Evicted
                    && !matches!(inst.state, InstanceState::Stopping { .. })
                    && has_live_holder(self.deps, &inst, now)
                {
                    return Ok(Next::Continue);
                }
                // Already Stopping: the first reason stays.
                inst.apply(InstanceEvent::StopRequested(reason), now)?;
                self.deps.store.put_instance(&inst)?;
                drop(guard);
                self.pending = None;
                self.finish_stop()
            }
            Some(SupervisorRequest::Restart {
                generation,
                caps_off,
                ..
            }) if generation == self.generation => {
                if inst.state.is_leaving() {
                    return Ok(Next::Continue);
                }
                // A stored hold keeps the new child back: the release launches it.
                if inst.hold.is_some() && !self.held {
                    self.held = true;
                    self.release_noted = false;
                    self.released_at = None;
                }
                // `up` and `restart` may store Restarting before they write the request.
                if inst.state != InstanceState::Restarting {
                    inst.apply(InstanceEvent::RestartRequested, now)?;
                }
                let listed = self.load(&inst).map_or_default(|(_, svc)| svc.capabilities);
                for cap in caps_off.into_iter().filter(|c| listed.contains(c)) {
                    let off = Grant::off();
                    inst.capabilities.insert(cap, off);
                }
                self.deps.store.put_instance(&inst)?;
                drop(guard);
                self.launched = None;
                // This request does the relaunch; an older pending one is stale.
                self.pending = None;
                self.finish_relaunch()
            }
            Some(_) | None => Ok(Next::Continue),
        }
    }

    fn try_request_stop(&mut self) -> Result<Next, AppError> {
        let Some((_guard, mut inst)) = self.lock_own()? else {
            return Ok(self.abandon());
        };
        let reason = StopReason::Requested;
        let req = SupervisorRequest::Stop {
            generation: self.generation.clone(),
            reason,
        };
        self.deps.store.put_request(&self.id, &req)?;
        inst.apply(InstanceEvent::StopRequested(reason), self.deps.clock.now())?;
        self.deps.store.put_instance(&inst)?;
        // The request can be lost or overwritten before it is taken; the tick then
        // finishes the stop.
        self.pending = Some(Pending::Stop);
        Ok(Next::Continue)
    }

    fn try_tick(&mut self) -> Result<Next, AppError> {
        let now = self.deps.clock.now();
        let linger_due = self.linger_until.is_some_and(|until| now >= until);
        if now < self.next_check && !linger_due {
            return Ok(Next::Continue);
        }
        self.next_check = now.plus(self.deps.settings.holder_check);
        match self.pending.take() {
            Some(Pending::Stop) => return self.finish_stop(),
            Some(Pending::Relaunch) => return self.finish_relaunch(),
            None => {}
        }
        // A lost notify: a stored request waits at most one holder check.
        if self.try_request()? == Next::Exit {
            return Ok(Next::Exit);
        }
        let Some((guard, mut inst)) = self.lock_own()? else {
            return Ok(self.abandon());
        };
        // A held instance may be Restarting: it has no child, and its linger still counts.
        let held_restart = inst.state == InstanceState::Restarting && inst.hold.is_some();
        if !held_restart
            && !matches!(
                inst.state,
                InstanceState::Starting | InstanceState::Ready | InstanceState::Crashed
            )
        {
            return Ok(Next::Continue);
        }
        let holders = holders(self.deps, &inst, now);
        let left: Vec<(SessionKey, String)> = holders
            .iter()
            .filter(|h| h.liveness == Liveness::Released)
            .map(|h| (h.claim.session.clone(), h.session.label.clone()))
            .collect();
        let live = holders.iter().filter(|h| h.is_live()).count();
        let (removed, kept): (Vec<_>, Vec<_>) = inst
            .holders
            .drain(..)
            .partition(|c| left.iter().any(|(key, _)| *key == c.session));
        inst.holders = kept;
        let action = lifetime_step(inst.linger_since, live, now, inst.linger);
        match action {
            LifetimeAction::StartLinger => inst.linger_since = Some(now),
            LifetimeAction::CancelLinger => inst.linger_since = None,
            LifetimeAction::Stop => {
                inst.apply(InstanceEvent::StopRequested(StopReason::LingerEnded), now)?;
            }
            LifetimeAction::Keep => {}
        }
        if action != LifetimeAction::Keep || !left.is_empty() {
            self.deps.store.put_instance(&inst)?;
        }
        for claim in &removed {
            record_left(self.deps, &inst, claim, now);
        }
        self.note_linger(&inst);
        for actor in left {
            emit(self.deps, &inst, Some(actor), EventKind::HolderLeft)?;
        }
        match action {
            LifetimeAction::StartLinger => {
                let until = now.plus(inst.linger);
                emit(self.deps, &inst, None, EventKind::Lingering { until })?;
            }
            LifetimeAction::Stop => {
                drop(guard);
                return self.finish_stop();
            }
            LifetimeAction::Keep | LifetimeAction::CancelLinger => {}
        }
        Ok(Next::Continue)
    }

    /// Launches the child of a held instance when every blocker is done or the time limit
    /// is over, and says in the log why when that is not a plain success.
    fn try_hold(&mut self) -> Result<Next, AppError> {
        let Some((_guard, mut inst)) = self.lock_own()? else {
            return Ok(self.abandon());
        };
        let Some(hold) = inst.hold.clone() else {
            self.held = false;
            return Ok(Next::Continue);
        };
        // A stop stored meanwhile arrives as a request.
        if !waiting(&inst) {
            return Ok(Next::Continue);
        }
        let now = self.deps.clock.now();
        let mut open = Vec::new();
        let mut failed = Vec::new();
        for blocker in &hold.waits_for {
            let current = self.deps.store.instance(&blocker.instance)?;
            if !blocker_done(blocker, current.as_ref()) {
                open.push(blocker.service.0.as_str());
            } else if current.as_ref().is_some_and(|c| {
                c.generation == blocker.generation
                    && (c.state == InstanceState::Crashed
                        || matches!(
                            c.readiness,
                            Some(ReadinessOutcome::TimedOut | ReadinessOutcome::Exited { .. })
                        ))
            }) {
                failed.push(blocker.service.0.as_str());
            }
        }
        let limit = now >= hold.until;
        if !open.is_empty() && !limit {
            return Ok(Next::Continue);
        }
        // A release that failed before it stored anything is tried again; its lines
        // are written once.
        if !self.release_noted {
            self.release_noted = true;
            if !failed.is_empty() {
                self.note(&format!(
                    "started after {} failed to become ready",
                    failed.join(", ")
                ));
            }
            if !open.is_empty() {
                let secs = now.since(inst.started_at).as_secs();
                self.note(&format!(
                    "started after waiting {secs} s for {}",
                    open.join(", ")
                ));
            }
        }
        self.released_at = Some(now);
        inst.hold = None;
        self.launch(&mut inst)?;
        self.held = false;
        Ok(Next::Continue)
    }

    /// Ends the child group, then (under the lock) Stopped, the file deleted (the log is
    /// kept), `Stopped` and one `CapabilitySlotFreed` per granted capability. A group that
    /// does not empty keeps the instance Stopping until a later tick.
    fn finish_stop(&mut self) -> Result<Next, AppError> {
        let emptied = self.end_child();
        let Some((_guard, mut inst)) = self.lock_own()? else {
            return Ok(self.abandon());
        };
        if !emptied {
            self.mark_not_empty()?;
            self.pending = Some(Pending::Stop);
            return Ok(Next::Continue);
        }
        let InstanceState::Stopping { reason } = inst.state else {
            return Err(AppError::Internal(format!(
                "instance {} is {:?}, not Stopping",
                self.id.0, inst.state
            )));
        };
        let now = self.deps.clock.now();
        inst.apply(InstanceEvent::GroupEmpty, now)?;
        self.deps.store.delete_instance(&self.id)?;
        // Claims removed earlier were recorded then; these are the ones left at the stop.
        for claim in &inst.holders {
            record_left(self.deps, &inst, claim, now);
        }
        // The driver reaps the child after this step; `finish` records the fact.
        if self.deps.telemetry.is_some() {
            self.stopped = Some(StoppedFact {
                at: now,
                reason,
                uptime_ms: now.0.saturating_sub(self.up_since(&inst, now).0),
            });
        }
        for kind in stop_events(&inst, reason) {
            emit(self.deps, &inst, None, kind)?;
        }
        Ok(Next::Exit)
    }

    /// Where the uptime of `inst` counts from: its start, or the end of its hold. An instance
    /// that is still held never ran, so its uptime is empty.
    fn up_since(&self, inst: &Instance, now: Timestamp) -> Timestamp {
        if inst.hold.is_some() {
            return now;
        }
        self.released_at.unwrap_or(inst.started_at)
    }

    /// Ends the child group and launches again on the same port, with the stored grants.
    fn finish_relaunch(&mut self) -> Result<Next, AppError> {
        let emptied = self.end_child();
        let Some((_guard, mut inst)) = self.lock_own()? else {
            return Ok(self.abandon());
        };
        // A Stop stored meanwhile arrives as a request.
        if inst.state != InstanceState::Restarting {
            return Ok(Next::Continue);
        }
        if !emptied {
            self.mark_not_empty()?;
            self.pending = Some(Pending::Relaunch);
            return Ok(Next::Continue);
        }
        // The child is gone; the release of the hold launches the next one.
        if inst.hold.is_some() {
            return Ok(Next::Continue);
        }
        self.launch(&mut inst)?;
        // A relaunch that spawned no child is recorded as a crash only.
        if self.launched.is_some() {
            self.deps.record(&self.project, &[Fact::Restarted]);
        }
        Ok(Next::Continue)
    }

    fn mark_not_empty(&self) -> Result<(), AppError> {
        let pgid = self.child.as_ref().map_or(0, |c| c.pgid);
        self.mark(&format!("group {pgid} did not empty"))?;
        Ok(())
    }

    /// The stop sequence on the child's group. Signals go only to a proven leader:
    /// the plan's stop signal (SIGTERM or SIGINT), up to `stop_grace` for the group to empty (polled every 100 ms), SIGKILL,
    /// up to `KILL_WAIT` for the group to end, then the adopted descendants. Returns
    /// whether the group is empty.
    fn end_child(&self) -> bool {
        let Some(c) = &self.child else {
            return true;
        };
        let d = self.deps;
        let proven = || may_signal(d.identity.probe(&c.identity));
        if proven() {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a stop signal that failed or was refused leaves the group as it is; the wait after it and the returned `group_empty` show the effect"
            )]
            let _ = d.signaller.terminate_group(c, self.stop_signal);
        }
        let mut empty = self.wait_group_empty(c.pgid, d.settings.stop_grace);
        if !empty && proven() {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a SIGKILL that failed or was refused leaves the group as it is; the wait after it and the returned `group_empty` show the effect"
            )]
            let _ = d.signaller.kill_group(c);
            // A descendant outside the group (setsid) becomes our child only when its
            // parent has ended, and SIGKILL takes effect later than `kill_group`
            // returns. `kill_adopted` sees only our children, so the group ends first.
            empty = self.wait_group_empty(c.pgid, KILL_WAIT);
        }
        self.kill_adopted();
        empty && d.signaller.group_empty(c.pgid)
    }

    /// Polls every 100 ms, for up to `limit`, until the group is empty. Returns whether it is.
    fn wait_group_empty(&self, pgid: u32, limit: Duration) -> bool {
        let d = self.deps;
        let mut waited = Duration::ZERO;
        loop {
            if d.signaller.group_empty(pgid) {
                return true;
            }
            if waited >= limit {
                return false;
            }
            d.clock.sleep(GROUP_POLL);
            waited += GROUP_POLL;
        }
    }

    /// Renders and spawns the child of `inst`, and records it. The caller holds the lock.
    fn launch(&mut self, inst: &mut Instance) -> Result<(), AppError> {
        let d = self.deps;
        let (cfg, svc) = match self.load(inst) {
            Ok(loaded) => loaded,
            Err(e) => return self.launch_failed(inst, &format!("cannot render launch: {e}")),
        };
        let rendered = peers(d, &cfg, &svc, inst)
            .and_then(|peers| {
                let (launch, plan) = render_launch(d, &cfg, &svc, inst, &peers.map)?;
                Ok((launch, plan, peers.missing))
            })
            .and_then(|(launch, plan, missing)| {
                let hash = service_in(
                    &cfg,
                    &svc,
                    inst.key.variant.as_ref(),
                    inst.variant_origin.is_adhoc(),
                )?
                .0
                .launch_hash();
                Ok((launch, plan, input_spec(d, &svc, &cfg.root)?, hash, missing))
            });
        let (launch, plan, inputs, launch_hash, missing) = match rendered {
            Ok(r) => r,
            Err(e) => return self.launch_failed(inst, &format!("cannot render launch: {e}")),
        };
        self.stop_signal = plan.stop_signal;
        if let Err(e) = d.logs.rotate_if_large(&self.id) {
            return self.launch_failed(inst, &format!("cannot open the log: {e}"));
        }
        // After the rotation, so that it stays in this launch's part of the log, and before
        // the offset, so that the readiness patterns do not scan it.
        for dep in &missing {
            self.note(&format!(
                "{} is not running; {} runs without it",
                dep.0, svc.name.0
            ));
        }
        let log_offset = match d.logs.end_offset(&self.id) {
            Ok(offset) => offset,
            Err(e) => return self.launch_failed(inst, &format!("cannot open the log: {e}")),
        };
        let now = d.clock.now();
        // Checked before the spawn, so that no child is spawned for a state that cannot
        // record it.
        let placeholder = ProcessIdentity {
            pid: 0,
            start_ticks: 0,
            boot_id: String::new(),
        };
        inst.clone().apply(spawned(placeholder, 0), now)?;
        let child = match d.spawner.spawn_child(&launch, &inst.log_path) {
            Ok(c) => c,
            Err(e) => return self.launch_failed(inst, &format!("cannot start: {e}")),
        };
        let ev = spawned(child.identity.clone(), child.pgid);
        self.child = Some(child);
        self.exit_usage = None;
        let before = inst.clone();
        // The config is read again at every launch, so a restart takes the checkout's
        // config as it is now.
        inst.config_hash = Some(launch_hash);
        inst.missing_deps = missing;
        let recorded = inst
            .apply(ev, now)
            .map_err(AppError::from)
            .and_then(|()| Ok(d.store.put_instance(inst)?));
        if let Err(e) = recorded {
            // A child that the store does not know must not keep running, and the
            // instance must not wait for it: it is Crashed. On this rare error path,
            // `end_child` polls for up to `stop_grace` while the caller holds the project
            // lock; other commands of the project wait that long (accepted).
            self.end_child();
            *inst = before;
            return self.launch_failed(inst, &format!("cannot record the child: {e}"));
        }
        self.launched = Some(Launched {
            log_offset,
            conflict_patterns: plan.port_conflict_patterns,
            inputs,
            check: plan.ready.check,
            deadline: now.plus(plan.ready.timeout),
            watch: Watch::Pending,
            // A relaunch counts from now; the first launch and a port retry from the
            // start, or from the end of the hold.
            cold_from: if inst.state == InstanceState::Restarting {
                now
            } else {
                self.released_at.unwrap_or(inst.started_at)
            },
        });
        Ok(())
    }

    /// Marks the instance Crashed. A log line that cannot be written does not stop that.
    fn launch_failed(&mut self, inst: &mut Instance, why: &str) -> Result<(), AppError> {
        self.note(why);
        inst.missing_deps.clear();
        self.crash(inst, None)
    }

    /// The project config and the service of `inst`, as the checkout has them now.
    fn load(&self, inst: &Instance) -> Result<(ProjectConfig, ServiceConfig), AppError> {
        let checkout = &inst.key.checkout;
        let loaded = self
            .deps
            .config
            .load(checkout, &self.deps.runtimes)?
            .ok_or_else(|| config_error(format!("no config covers {}", checkout.display())))?;
        let svc = loaded
            .config
            .services
            .get(&inst.key.service)
            .cloned()
            .ok_or_else(|| config_error(format!("unknown service '{}'", inst.key.service.0)))?;
        Ok((loaded.config, svc))
    }
}

impl Drop for Supervisor<'_> {
    // A driver that never reported the reaped exit still gets its stop counted.
    fn drop(&mut self) {
        self.finish(None);
    }
}

fn spawned(child: ProcessIdentity, pgid: u32) -> InstanceEvent {
    InstanceEvent::ChildSpawned { child, pgid }
}

/// Whether `outcome` makes the instance Ready.
fn is_ready(outcome: ReadinessOutcome) -> bool {
    matches!(
        outcome,
        ReadinessOutcome::Answered | ReadinessOutcome::Listening
    )
}

/// Whether readiness is still awaited: the new child of a start or a relaunch.
fn waiting(inst: &Instance) -> bool {
    matches!(
        inst.state,
        InstanceState::Starting | InstanceState::Restarting
    )
}
