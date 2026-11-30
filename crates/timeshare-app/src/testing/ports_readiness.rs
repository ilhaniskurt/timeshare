use super::lock_of;
use crate::ports::port_probe::{ListenerInfo, PortProbe};
use crate::ports::readiness::{ProbeOnce, ReadinessProbe};
use crate::runtime::ReadyCheck;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct PortState {
    bound: BTreeSet<u16>,
    listeners: BTreeMap<u16, ListenerInfo>,
}

/// Ports are bindable unless marked bound.
#[derive(Default)]
pub struct FakePortProbe(Mutex<PortState>);

impl FakePortProbe {
    pub fn set_bound(&self, port: u16, bound: bool) {
        let mut st = lock_of(&self.0);
        if bound {
            st.bound.insert(port);
        } else {
            st.bound.remove(&port);
        }
    }
    pub fn set_listener(&self, port: u16, info: Option<ListenerInfo>) {
        let mut st = lock_of(&self.0);
        match info {
            Some(info) => st.listeners.insert(port, info),
            None => st.listeners.remove(&port),
        };
    }
}

impl PortProbe for FakePortProbe {
    fn bindable(&self, port: u16) -> bool {
        !lock_of(&self.0).bound.contains(&port)
    }
    fn listener(&self, port: u16) -> Option<ListenerInfo> {
        lock_of(&self.0).listeners.get(&port).cloned()
    }
}

/// A hook that runs during a probe, on the probing thread.
type ProbeHook = Arc<dyn Fn(u16) + Send + Sync>;

/// Scripted readiness per port. The last result repeats; unscripted ports give `Nothing`.
#[derive(Default)]
pub struct FakeReadiness {
    scripts: Mutex<BTreeMap<u16, Vec<ProbeOnce>>>,
    on_probe: Mutex<Option<ProbeHook>>,
}

impl FakeReadiness {
    pub fn script(&self, port: u16, results: Vec<ProbeOnce>) {
        lock_of(&self.scripts).insert(port, results);
    }

    /// Runs `f` with the port during each probe, before the result is returned.
    pub fn on_probe(&self, f: Box<dyn Fn(u16) + Send + Sync>) {
        *lock_of(&self.on_probe) = Some(Arc::from(f));
    }
}

impl ReadinessProbe for FakeReadiness {
    fn probe(&self, port: u16, _: &str, _: &ReadyCheck) -> ProbeOnce {
        let hook = lock_of(&self.on_probe).clone();
        if let Some(f) = hook {
            f(port);
        }
        let mut scripts = lock_of(&self.scripts);
        match scripts.get_mut(&port) {
            Some(s) if s.len() > 1 => s.remove(0),
            Some(s) => s.first().copied().unwrap_or(ProbeOnce::Nothing),
            None => ProbeOnce::Nothing,
        }
    }
}
