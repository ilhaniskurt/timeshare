use super::lock_of;
use crate::ports::session::{
    CallerHint, CallerIdentity, IdSourceKind, IdentityError, SessionResolver,
};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use timeshare_domain::ids::SessionId;
use timeshare_domain::session::HolderKind;

/// A settable caller.
pub struct FakeSessions {
    caller: Mutex<Result<CallerIdentity, IdentityError>>,
    agent_detected: AtomicBool,
}

impl FakeSessions {
    /// The default caller: agent `sess-test`, label `test`, no anchor.
    pub fn default_caller() -> CallerIdentity {
        CallerIdentity {
            session_id: SessionId("sess-test".into()),
            label: "test".into(),
            kind: HolderKind::Agent,
            anchor: None,
            source: IdSourceKind::EnvClaudeSessionId,
        }
    }
    pub fn set_caller(&self, caller: Result<CallerIdentity, IdentityError>) {
        *lock_of(&self.caller) = caller;
    }
    /// Sets what `agent_session_detected` returns (false by default).
    pub fn set_agent_session_detected(&self, detected: bool) {
        self.agent_detected.store(detected, Ordering::SeqCst);
    }
}

impl Default for FakeSessions {
    fn default() -> Self {
        Self {
            caller: Mutex::new(Ok(Self::default_caller())),
            agent_detected: AtomicBool::new(false),
        }
    }
}

impl SessionResolver for FakeSessions {
    /// The set caller, under the label of the hint when it has one, as the real resolver.
    fn resolve(&self, hint: &CallerHint) -> Result<CallerIdentity, IdentityError> {
        let mut caller = lock_of(&self.caller).clone()?;
        if let Some(label) = &hint.label {
            caller.label.clone_from(label);
        }
        Ok(caller)
    }
    fn agent_session_detected(&self) -> bool {
        self.agent_detected.load(Ordering::SeqCst)
    }
}
