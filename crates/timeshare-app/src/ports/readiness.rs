use crate::runtime::ReadyCheck;

/// The result of one readiness attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeOnce {
    Answered,
    Listening,
    Nothing,
}

/// Makes one readiness attempt against a local port.
pub trait ReadinessProbe: Send + Sync {
    fn probe(&self, port: u16, scheme: &str, check: &ReadyCheck) -> ProbeOnce;
}
