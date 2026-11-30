//! `timeshare __supervise <id>`: drives the app's [`Supervisor`] against real processes.
//!
//! One `current_thread` runtime. Every supervisor step, and every `reap_adopted` and
//! `kill_adopted`, runs on this one thread between `select!` arms, so neither runs while
//! a step's `std::process::Command` (git, fingerprinting) runs. Only the blocking
//! `wait_child` on the main child runs on a blocking thread.

use crate::signals::StopSignals;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;
use timeshare_app::deps::Deps;
use timeshare_app::ports::process::{ChildHandle, ExitInfo, SpawnError};
use timeshare_app::usecases::TAG;
use timeshare_app::usecases::supervise::{Next, Supervisor};
use timeshare_domain::ids::InstanceId;
use timeshare_platform_linux::signal::unblock_notify;
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// A step that fails keeps its deadline; this floor keeps it from spinning.
const MIN_SLEEP: Duration = Duration::from_millis(10);
/// How long a finished stop waits for the reaped exit of its child, for the resource
/// use of the `Stopped` fact. The group is already empty, so the exit is due at once.
const EXIT_WAIT: Duration = Duration::from_secs(2);

/// The result of one `wait_child`, tagged with the wait that produced it.
type Waited = (u64, Result<ExitInfo, SpawnError>);

/// Runs the supervisor of `id` until it exits: 0 when it is done, 1 when it cannot boot.
pub(crate) fn run(deps: &Deps, id: &InstanceId) -> ExitCode {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => return boot_failed(deps, id, &format!("cannot start the runtime: {e}")),
    };
    let code = rt.block_on(drive(deps, id));
    // A wait on a child that could not be stopped must not keep this process alive.
    rt.shutdown_background();
    code
}

/// Writes a line of the supervisor process into the instance's log.
#[expect(
    clippy::let_underscore_must_use,
    reason = "the instance log is the only output of the detached supervisor; when it cannot be written, the line has no other place"
)]
fn log_line(deps: &Deps, id: &InstanceId, text: &str) {
    let _ = deps.logs.mark(id, &format!("{TAG} {text}"));
}

fn boot_failed(deps: &Deps, id: &InstanceId, why: &str) -> ExitCode {
    log_line(deps, id, &format!("supervisor boot failed: {why}"));
    ExitCode::from(1)
}

struct Signals {
    usr1: Signal,
    chld: Signal,
    stop: StopSignals,
}

impl Signals {
    fn new() -> std::io::Result<Self> {
        Ok(Self {
            usr1: signal(SignalKind::user_defined1())?,
            chld: signal(SignalKind::child())?,
            stop: StopSignals::new()?,
        })
    }
}

/// Waits once on each new child. A result from an older wait (a child that a restart or
/// a port retry replaced) carries an old generation and is dropped.
struct Waits {
    generation: u64,
    current: Option<ChildHandle>,
    /// A wait on `current` runs and its result has not been taken.
    open: bool,
    tx: UnboundedSender<Waited>,
}

impl Waits {
    fn follow(&mut self, deps: &Deps, child: Option<&ChildHandle>) {
        if child == self.current.as_ref() {
            return;
        }
        self.current = child.cloned();
        self.generation += 1;
        self.open = child.is_some();
        let Some(c) = child.cloned() else {
            return;
        };
        let (generation, tx, spawner) =
            (self.generation, self.tx.clone(), Arc::clone(&deps.spawner));
        tokio::task::spawn_blocking(move || {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a closed channel means that the supervisor loop ended; then no one needs this exit"
            )]
            let _ = tx.send((generation, caught(|| spawner.wait_child(&c))));
        });
    }

    /// The result of the open wait on the current child, if it comes within `limit`.
    async fn last(
        &mut self,
        rx: &mut UnboundedReceiver<Waited>,
        limit: Duration,
    ) -> Option<Result<ExitInfo, SpawnError>> {
        if !self.open {
            return None;
        }
        let found = tokio::time::timeout(limit, recv_generation(rx, self.generation));
        let waited = found.await.ok().flatten();
        self.open = waited.is_none();
        waited
    }
}

/// The next result of the wait with `generation`; `None` when the channel is closed.
async fn recv_generation(
    rx: &mut UnboundedReceiver<Waited>,
    generation: u64,
) -> Option<Result<ExitInfo, SpawnError>> {
    while let Some((found, waited)) = rx.recv().await {
        if found == generation {
            return Some(waited);
        }
    }
    None
}

/// `wait`, with a panic turned into an error, so that the loop still gets a result and
/// treats the child as exited.
fn caught<T>(wait: impl FnOnce() -> Result<T, SpawnError>) -> Result<T, SpawnError> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(wait))
        .unwrap_or_else(|_| Err(SpawnError::Io("wait_child panicked".into())))
}

/// Registers every signal stream, then boots. The default action of SIGUSR1 ends
/// the process, so a notify that came before its handler would orphan the child that
/// `boot` spawns. A registered stream buffers the signal until the loop reads it. The
/// spawner starts this process with SIGUSR1 blocked, which covers the time before the
/// streams exist; the block ends here, before `boot` starts a thread or a child.
fn start<'a>(deps: &'a Deps, id: &InstanceId) -> Result<(Signals, Supervisor<'a>), ExitCode> {
    let sig = Signals::new()
        .and_then(|sig| unblock_notify().map(|()| sig))
        .map_err(|e| boot_failed(deps, id, &format!("cannot handle signals: {e}")))?;
    let sup = Supervisor::boot(deps, id).map_err(|e| boot_failed(deps, id, &e.to_string()))?;
    Ok((sig, sup))
}

async fn drive(deps: &Deps, id: &InstanceId) -> ExitCode {
    let (mut sig, mut sup) = match start(deps, id) {
        Ok(started) => started,
        Err(code) => return code,
    };
    let (tx, mut rx) = unbounded_channel::<Waited>();
    let mut waits = Waits {
        generation: 0,
        current: None,
        open: false,
        tx,
    };
    loop {
        waits.follow(deps, sup.child());
        let pause = sup.next_deadline().max(MIN_SLEEP);
        let next = tokio::select! {
            Some((generation, waited)) = rx.recv() => {
                if generation == waits.generation {
                    waits.open = false;
                    sup.on_child_exit(exit_info(deps, id, waited))
                } else {
                    Next::Continue
                }
            }
            _ = sig.usr1.recv() => sup.on_request(),
            _ = sig.chld.recv() => {
                deps.spawner.reap_adopted();
                Next::Continue
            }
            () = sig.stop.recv() => stop_requested(&mut sup),
            () = tokio::time::sleep(pause) => match sup.poll_readiness() {
                // Each step does nothing until it is due; the holder check also runs
                // while readiness is still awaited.
                Next::Continue => sup.on_tick(),
                Next::Exit => Next::Exit,
            },
        };
        if next == Next::Exit {
            // Only with telemetry on: the `Stopped` fact takes the usage of the exit.
            if sup.awaits_exit() {
                let waited = waits.last(&mut rx, EXIT_WAIT).await;
                sup.finish(waited.map(|w| exit_info(deps, id, w)));
            }
            return ExitCode::SUCCESS;
        }
    }
}

fn stop_requested(sup: &mut Supervisor<'_>) -> Next {
    match sup.request_stop() {
        Next::Continue => sup.on_request(),
        Next::Exit => Next::Exit,
    }
}

/// A failed wait is logged and reported as an exit with no code and no signal, so
/// that the instance does not wait for an exit that is never reported.
fn exit_info(deps: &Deps, id: &InstanceId, waited: Result<ExitInfo, SpawnError>) -> ExitInfo {
    waited.unwrap_or_else(|e| {
        log_line(deps, id, &format!("cannot wait for the child: {e}"));
        ExitInfo {
            code: None,
            signal: None,
            usage: None,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use timeshare_app::testing::TestResult;

    /// What `start` relies on: once the streams exist, a SIGUSR1 does not end the
    /// process and the loop receives it later.
    #[test]
    fn registered_sigusr1_is_buffered_not_fatal() -> TestResult {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        rt.block_on(async {
            let mut sig = Signals::new()?;
            let sent = Command::new("kill")
                .args(["-USR1", &std::process::id().to_string()])
                .status()?;
            assert!(sent.success());
            let got = tokio::time::timeout(Duration::from_secs(5), sig.usr1.recv()).await;
            assert_eq!(got, Ok(Some(())));
            Ok(())
        })
    }

    #[test]
    fn a_panicking_wait_is_an_error() {
        #[expect(
            clippy::panic,
            reason = "the scripted panic that `caught` must turn into an error"
        )]
        let got: Result<(), SpawnError> = caught(|| panic!("boom"));
        assert_eq!(got, Err(SpawnError::Io("wait_child panicked".into())));
        assert_eq!(caught(|| Ok::<_, SpawnError>(7)), Ok(7));
    }
}
