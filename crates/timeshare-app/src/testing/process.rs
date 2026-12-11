use super::lock_of;
use crate::ports::process::{
    ChildHandle, ExitInfo, ProcessIdentityProbe, ProcessSignaller, ProcessSpawner, ResolvedLaunch,
    SignalError, SpawnError,
};
use crate::runtime::StopSignal;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};
use timeshare_domain::dev_run::DevRunId;
use timeshare_domain::ids::{InstanceId, ProjectId};
use timeshare_domain::process::{ProbeResult, ProcessIdentity};

/// Boot id of every fake process.
pub const FAKE_BOOT: &str = "boot-test";

const SIGINT: i32 = 2;
const SIGTERM: i32 = 15;
const SIGKILL: i32 = 9;
const WAIT_LIMIT: Duration = Duration::from_secs(10);

type SupervisorHook = Arc<dyn Fn(&InstanceId) + Send + Sync>;
type ChildHook = Arc<dyn Fn() + Send + Sync>;
type DevRunFn = dyn Fn(&ProjectId, &DevRunId) + Send + Sync;
type DevRunHook = Arc<DevRunFn>;

struct SpawnState {
    next_pid: u32,
    supervisors: Vec<InstanceId>,
    dev_runs: Vec<DevRunId>,
    fail_dev_run: Option<SpawnError>,
    launches: Vec<(ResolvedLaunch, PathBuf)>,
}

/// Records spawns and hands out fake identities (pids from 1000, `start_ticks` 1, boot `boot-test`).
/// New processes and child groups become live in the shared [`FakeProcesses`].
pub struct FakeSpawner {
    state: Mutex<SpawnState>,
    hook: Mutex<Option<SupervisorHook>>,
    child_hook: Mutex<Option<ChildHook>>,
    dev_run_hook: Mutex<Option<DevRunHook>>,
    processes: Arc<FakeProcesses>,
}

impl FakeSpawner {
    pub fn new(processes: Arc<FakeProcesses>) -> Self {
        Self {
            state: Mutex::new(SpawnState {
                next_pid: 1000,
                supervisors: Vec::new(),
                dev_runs: Vec::new(),
                fail_dev_run: None,
                launches: Vec::new(),
            }),
            hook: Mutex::new(None),
            child_hook: Mutex::new(None),
            dev_run_hook: Mutex::new(None),
            processes,
        }
    }

    /// Runs `f` after each `spawn_supervisor`.
    ///
    /// The hook runs while the caller may hold the project lock, so it must not take
    /// the project lock. Record the spawn and drive the supervisor afterwards.
    pub fn on_spawn_supervisor(&self, f: Box<dyn Fn(&InstanceId) + Send + Sync>) {
        *lock_of(&self.hook) = Some(Arc::from(f));
    }

    /// Runs `f` after each `spawn_dev_run`, like [`FakeSpawner::on_spawn_supervisor`].
    pub fn on_spawn_dev_run(&self, f: Box<DevRunFn>) {
        *lock_of(&self.dev_run_hook) = Some(Arc::from(f));
    }

    /// The next `spawn_dev_run` fails with `e`, and records and runs nothing.
    pub fn fail_dev_run_next(&self, e: SpawnError) {
        lock_of(&self.state).fail_dev_run = Some(e);
    }

    /// Dev runs whose starter was spawned, in order.
    pub fn dev_runs(&self) -> Vec<DevRunId> {
        lock_of(&self.state).dev_runs.clone()
    }

    /// Runs `f` at the start of each `spawn_child`.
    pub fn on_spawn_child(&self, f: Box<dyn Fn() + Send + Sync>) {
        *lock_of(&self.child_hook) = Some(Arc::from(f));
    }

    /// Instances whose supervisor was spawned, in order.
    pub fn supervisors(&self) -> Vec<InstanceId> {
        lock_of(&self.state).supervisors.clone()
    }

    /// Child launches and their log paths, in order.
    pub fn launches(&self) -> Vec<(ResolvedLaunch, PathBuf)> {
        lock_of(&self.state).launches.clone()
    }

    fn next_identity(&self) -> ProcessIdentity {
        let mut st = lock_of(&self.state);
        let pid = st.next_pid;
        st.next_pid += 1;
        let id = ProcessIdentity {
            pid,
            start_ticks: 1,
            boot_id: FAKE_BOOT.into(),
        };
        self.processes.add_live(id.clone());
        id
    }
}

impl ProcessSpawner for FakeSpawner {
    fn spawn_supervisor(&self, id: &InstanceId) -> Result<ProcessIdentity, SpawnError> {
        let identity = self.next_identity();
        lock_of(&self.state).supervisors.push(id.clone());
        let hook = lock_of(&self.hook).clone();
        if let Some(hook) = hook {
            hook(id);
        }
        Ok(identity)
    }
    fn spawn_dev_run(
        &self,
        project: &ProjectId,
        id: &DevRunId,
    ) -> Result<ProcessIdentity, SpawnError> {
        let failure = lock_of(&self.state).fail_dev_run.take();
        if let Some(e) = failure {
            return Err(e);
        }
        let identity = self.next_identity();
        lock_of(&self.state).dev_runs.push(id.clone());
        let hook = lock_of(&self.dev_run_hook).clone();
        if let Some(hook) = hook {
            hook(project, id);
        }
        Ok(identity)
    }
    fn spawn_child(&self, l: &ResolvedLaunch, log: &Path) -> Result<ChildHandle, SpawnError> {
        let hook = lock_of(&self.child_hook).clone();
        if let Some(hook) = hook {
            hook();
        }
        let identity = self.next_identity();
        lock_of(&self.state)
            .launches
            .push((l.clone(), log.to_path_buf()));
        self.processes.add_group(identity.pid);
        Ok(ChildHandle {
            pgid: identity.pid,
            identity,
        })
    }
    /// Panics if the child has not exited within 10 s.
    fn wait_child(&self, c: &ChildHandle) -> Result<ExitInfo, SpawnError> {
        self.processes.wait_exit(c.identity.pid)
    }
    fn become_subreaper(&self) -> Result<(), SpawnError> {
        Ok(())
    }
    fn reap_adopted(&self) -> Vec<u32> {
        Vec::new()
    }
}

#[derive(Default)]
struct ProcState {
    live: BTreeMap<u32, ProcessIdentity>,
    unreadable: BTreeSet<u32>,
    groups: BTreeSet<u32>,
    stubborn: BTreeSet<u32>,
    kept: BTreeSet<u32>,
    slow: BTreeMap<u32, u32>,
    dying: BTreeMap<u32, u32>,
    escaped: BTreeMap<u32, u32>,
    exits: BTreeMap<u32, ExitInfo>,
    reaped: BTreeSet<u32>,
    terminated: Vec<(u32, StopSignal)>,
    killed: Vec<u32>,
    notified: Vec<ProcessIdentity>,
    supervisors_terminated: Vec<ProcessIdentity>,
    notify_failure: Option<SignalError>,
    terminate_failure: Option<SignalError>,
    adopted_failure: Option<SignalError>,
    adopted_kills: usize,
    own: Option<ProcessIdentity>,
}

impl ProcState {
    fn probe(&self, id: &ProcessIdentity) -> ProbeResult {
        if self.unreadable.contains(&id.pid) {
            return ProbeResult::Unreadable;
        }
        match self.live.get(&id.pid) {
            Some(cur) => ProcessIdentity::compare(id, cur),
            None => ProbeResult::Gone,
        }
    }

    fn require_same(&self, id: &ProcessIdentity) -> Result<(), SignalError> {
        if self.probe(id) == ProbeResult::Same {
            Ok(())
        } else {
            Err(SignalError::Unproven)
        }
    }

    /// The group leader `pid` ends: gone from the table, group empty (unless kept), exit waiting.
    fn end(&mut self, pid: u32, info: ExitInfo) {
        self.live.remove(&pid);
        if !self.kept.contains(&pid) {
            self.groups.remove(&pid);
        }
        self.exits.insert(pid, info);
    }

    /// One look at the process table by `group_empty` or `kill_adopted`. A killed slow
    /// group is still alive for as many looks as `die_slowly` set, then it ends.
    fn look(&mut self) {
        let due: Vec<u32> = self
            .dying
            .iter_mut()
            .filter_map(|(pgid, left)| match left.checked_sub(1) {
                Some(l) => {
                    *left = l;
                    None
                }
                None => Some(*pgid),
            })
            .collect();
        for pgid in due {
            self.dying.remove(&pgid);
            self.end(pgid, killed());
        }
    }
}

fn killed() -> ExitInfo {
    ExitInfo {
        code: None,
        signal: Some(SIGKILL),
        usage: None,
    }
}

/// Fake process table and signaller. Signals check the identity first, like the real one.
///
/// A child is the leader of a group whose pgid is its pid. Emptying a group ends the leader.
#[derive(Default)]
pub struct FakeProcesses {
    state: Mutex<ProcState>,
    exited: Condvar,
}

impl FakeProcesses {
    /// `own` returns `id` from now on (it is `None` by default).
    pub fn set_own(&self, id: ProcessIdentity) {
        lock_of(&self.state).own = Some(id);
    }
    pub fn add_live(&self, id: ProcessIdentity) {
        lock_of(&self.state).live.insert(id.pid, id);
    }
    /// The process `pid` is gone.
    pub fn kill(&self, pid: u32) {
        lock_of(&self.state).live.remove(&pid);
    }
    /// Probes of `pid` return `Unreadable`.
    pub fn set_unreadable(&self, pid: u32) {
        lock_of(&self.state).unreadable.insert(pid);
    }
    pub fn add_group(&self, pgid: u32) {
        lock_of(&self.state).groups.insert(pgid);
    }
    /// The group ignores SIGTERM: `terminate_group` leaves it running; only `kill_group` ends it.
    pub fn set_stubborn(&self, pgid: u32) {
        lock_of(&self.state).stubborn.insert(pgid);
    }
    /// The group keeps other members after its leader ends, so `group_empty` stays false.
    pub fn keep_group(&self, pgid: u32) {
        lock_of(&self.state).kept.insert(pgid);
    }
    /// SIGKILL takes effect late: after `kill_group` the group is still alive for the
    /// next `looks` calls of `group_empty` or `kill_adopted`, then it ends.
    pub fn die_slowly(&self, pgid: u32, looks: u32) {
        lock_of(&self.state).slow.insert(pgid, looks);
    }
    /// A live descendant `escaped` (a pid) of the leader of group `pgid` that left the
    /// group (`setsid`). `kill_group` does not reach it. It is adopted, and so in reach
    /// of `kill_adopted`, only after the leader ended.
    pub fn add_escaped(&self, pgid: u32, escaped: u32) {
        lock_of(&self.state).escaped.insert(escaped, pgid);
    }
    /// Escaped descendants that are still alive.
    pub fn escaped(&self) -> Vec<u32> {
        lock_of(&self.state).escaped.keys().copied().collect()
    }
    /// The other members of group `pgid` end, so `group_empty` is true.
    pub fn empty_group(&self, pgid: u32) {
        let mut st = lock_of(&self.state);
        st.groups.remove(&pgid);
        st.kept.remove(&pgid);
    }
    /// Ends child `pid`: it is no longer live, its group is empty, and `wait_child` returns `info`.
    pub fn exit_child(&self, pid: u32, info: ExitInfo) {
        lock_of(&self.state).end(pid, info);
        self.exited.notify_all();
    }
    /// Pgids sent `terminate_group`, in order.
    pub fn terminated(&self) -> Vec<u32> {
        lock_of(&self.state)
            .terminated
            .iter()
            .map(|(pgid, _)| *pgid)
            .collect()
    }
    /// Pgids sent `terminate_group` with the signal, in order.
    pub fn stop_signals(&self) -> Vec<(u32, StopSignal)> {
        lock_of(&self.state).terminated.clone()
    }
    /// Pgids sent `kill_group`, in order.
    pub fn killed(&self) -> Vec<u32> {
        lock_of(&self.state).killed.clone()
    }
    /// The next `notify_supervisor` of a proven supervisor returns `e` and notifies nothing.
    pub fn fail_notify_next(&self, e: SignalError) {
        lock_of(&self.state).notify_failure = Some(e);
    }
    /// The next `terminate_supervisor` of a proven supervisor returns `e` and signals nothing.
    pub fn fail_terminate_supervisor_next(&self, e: SignalError) {
        lock_of(&self.state).terminate_failure = Some(e);
    }
    /// The next `kill_adopted` returns `e` and kills nothing, like the real one when
    /// adopted processes stay alive (`Io`) or one is not proven (`Unproven`).
    pub fn fail_adopted_next(&self, e: SignalError) {
        lock_of(&self.state).adopted_failure = Some(e);
    }
    /// Supervisors notified, in order.
    pub fn notified(&self) -> Vec<ProcessIdentity> {
        lock_of(&self.state).notified.clone()
    }
    /// Supervisors sent `terminate_supervisor`, in order. Only a proven one is recorded.
    pub fn supervisors_terminated(&self) -> Vec<ProcessIdentity> {
        lock_of(&self.state).supervisors_terminated.clone()
    }
    /// How often `kill_adopted` ran.
    pub fn adopted_kills(&self) -> usize {
        lock_of(&self.state).adopted_kills
    }

    fn wait_exit(&self, pid: u32) -> Result<ExitInfo, SpawnError> {
        let deadline = Instant::now() + WAIT_LIMIT;
        let mut st = lock_of(&self.state);
        loop {
            if let Some(info) = st.exits.remove(&pid) {
                st.reaped.insert(pid);
                return Ok(info);
            }
            if st.reaped.contains(&pid) {
                return Err(SpawnError::Io(format!("child {pid} was already reaped")));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(
                !left.is_zero(),
                "FakeSpawner: child {pid} did not exit within 10 s"
            );
            st = self
                .exited
                .wait_timeout(st, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

impl ProcessIdentityProbe for FakeProcesses {
    fn probe(&self, id: &ProcessIdentity) -> ProbeResult {
        lock_of(&self.state).probe(id)
    }
    fn current(&self, pid: u32) -> Option<ProcessIdentity> {
        let st = lock_of(&self.state);
        if st.unreadable.contains(&pid) {
            return None;
        }
        st.live.get(&pid).cloned()
    }
    fn own(&self) -> Option<ProcessIdentity> {
        lock_of(&self.state).own.clone()
    }
}

/// Like the real signaller: a handle whose process does not lead its group is unproven.
fn require_leader(c: &ChildHandle) -> Result<(), SignalError> {
    if c.identity.pid == c.pgid {
        Ok(())
    } else {
        Err(SignalError::Unproven)
    }
}

impl ProcessSignaller for FakeProcesses {
    fn terminate_group(&self, c: &ChildHandle, sig: StopSignal) -> Result<(), SignalError> {
        {
            let mut st = lock_of(&self.state);
            require_leader(c)?;
            st.require_same(&c.identity)?;
            st.terminated.push((c.pgid, sig));
            if st.stubborn.contains(&c.pgid) {
                return Ok(());
            }
            st.end(
                c.pgid,
                ExitInfo {
                    code: None,
                    signal: Some(match sig {
                        StopSignal::Term => SIGTERM,
                        StopSignal::Int => SIGINT,
                    }),
                    usage: None,
                },
            );
        }
        self.exited.notify_all();
        Ok(())
    }
    fn kill_group(&self, c: &ChildHandle) -> Result<(), SignalError> {
        {
            let mut st = lock_of(&self.state);
            require_leader(c)?;
            st.require_same(&c.identity)?;
            st.killed.push(c.pgid);
            match st.slow.get(&c.pgid).copied() {
                Some(looks) => {
                    st.dying.insert(c.pgid, looks);
                }
                None => st.end(c.pgid, killed()),
            }
        }
        self.exited.notify_all();
        Ok(())
    }
    fn group_empty(&self, pgid: u32) -> bool {
        if pgid == 0 {
            return false;
        }
        let mut st = lock_of(&self.state);
        st.look();
        !st.groups.contains(&pgid)
    }
    fn kill_adopted(&self) -> Result<(), SignalError> {
        let mut st = lock_of(&self.state);
        st.look();
        st.adopted_kills += 1;
        if let Some(e) = st.adopted_failure.take() {
            return Err(e);
        }
        let ProcState { escaped, live, .. } = &mut *st;
        escaped.retain(|_, leader| live.contains_key(leader));
        Ok(())
    }
    fn notify_supervisor(&self, s: &ProcessIdentity) -> Result<(), SignalError> {
        let mut st = lock_of(&self.state);
        st.require_same(s)?;
        if let Some(e) = st.notify_failure.take() {
            return Err(e);
        }
        st.notified.push(s.clone());
        Ok(())
    }
    fn terminate_supervisor(&self, s: &ProcessIdentity) -> Result<(), SignalError> {
        let mut st = lock_of(&self.state);
        st.require_same(s)?;
        if let Some(e) = st.terminate_failure.take() {
            return Err(e);
        }
        st.supervisors_terminated.push(s.clone());
        Ok(())
    }
}
