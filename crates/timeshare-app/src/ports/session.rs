use std::collections::BTreeMap;
use std::fmt;
use timeshare_domain::ids::SessionId;
use timeshare_domain::process::ProcessIdentity;
use timeshare_domain::session::{HolderKind, SessionKey};

/// The names of the environment variables that more than one module reads.
pub mod env {
    pub const STATE_DIR: &str = "TIMESHARE_STATE_DIR";
    pub const HOLDER_CHECK_MS: &str = "TIMESHARE_HOLDER_CHECK_MS";
    pub const STOP_GRACE_MS: &str = "TIMESHARE_STOP_GRACE_MS";
    pub const IDLE_PARK_MS: &str = "TIMESHARE_IDLE_PARK_MS";
    pub const PORT_RANGE: &str = "TIMESHARE_PORT_RANGE";
    pub const SESSION: &str = "TIMESHARE_SESSION";
    pub const CLAUDECODE: &str = "CLAUDECODE";
    pub const CLAUDE_CODE_SESSION_ID: &str = "CLAUDE_CODE_SESSION_ID";
}

/// The environment variables of the caller, captured once.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EnvSnapshot {
    vars: BTreeMap<String, String>,
}

impl EnvSnapshot {
    /// The current process environment (variables that are not UTF-8 are left out).
    pub fn capture() -> Self {
        std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .collect()
    }

    /// The value of `key`; an empty value counts as unset.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.vars
            .get(key)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    }

    /// Whether `CLAUDECODE` or `CLAUDE_CODE_SESSION_ID` is set: an agent session runs
    /// this command.
    pub fn has_claude_env(&self) -> bool {
        self.get(env::CLAUDECODE).is_some() || self.get(env::CLAUDE_CODE_SESSION_ID).is_some()
    }
}

impl<K: Into<String>, V: Into<String>> FromIterator<(K, V)> for EnvSnapshot {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        Self {
            vars: iter
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
        }
    }
}

/// Which entry point is asking: the anchor rule and the id order differ.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallerMode {
    Cli,
    Hook,
    Mcp,
}

/// Where the caller's session id came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdSourceKind {
    Flag,
    HookStdin,
    EnvClaudeSessionId,
    EnvTimeshareSession,
    AnchorRegistry,
    /// An agent known only by its anchor process (`anchor-<pid>-<ticks>`).
    Anchor,
    Human,
}

/// What the entry point knows about its caller.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CallerHint {
    pub explicit_session: Option<String>,
    pub hook_session: Option<String>,
    pub label: Option<String>,
}

/// Who is calling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallerIdentity {
    /// For humans: `"user:<uid>:<tty>"`.
    pub session_id: SessionId,
    pub label: String,
    pub kind: HolderKind,
    pub anchor: Option<ProcessIdentity>,
    pub source: IdSourceKind,
}

const HUMAN_PREFIX: &str = "user:";

impl CallerIdentity {
    /// A human caller, with the session id `user:<uid>:<tty>`. Without a `label` it is
    /// `you@<tty>`. `shell` is the nearest shell above the caller.
    pub fn human(
        uid: u32,
        tty: &str,
        label: Option<String>,
        shell: Option<ProcessIdentity>,
    ) -> Self {
        Self {
            session_id: SessionId(format!("{HUMAN_PREFIX}{uid}:{tty}")),
            label: label.unwrap_or_else(|| format!("you@{tty}")),
            kind: HolderKind::Human,
            anchor: shell,
            source: IdSourceKind::Human,
        }
    }

    /// Humans key by uid, anchored agents by anchor, other callers by session id
    /// (a human id that does not parse also keys by session id).
    pub fn key(&self) -> SessionKey {
        if self.kind == HolderKind::Human {
            let uid = self
                .session_id
                .0
                .strip_prefix(HUMAN_PREFIX)
                .and_then(|rest| rest.split(':').next())
                .and_then(|uid| uid.parse().ok());
            return match uid {
                Some(uid) => SessionKey::Human { uid },
                None => SessionKey::Id(self.session_id.clone()),
            };
        }
        match &self.anchor {
            Some(a) => SessionKey::Anchor {
                pid: a.pid,
                start_ticks: a.start_ticks,
                boot_id: a.boot_id.clone(),
            },
            None => SessionKey::Id(self.session_id.clone()),
        }
    }
}

/// Finds the caller's session.
pub trait SessionResolver: Send + Sync {
    fn resolve(&self, hint: &CallerHint) -> Result<CallerIdentity, IdentityError>;
    /// Whether the environment says an agent session runs this command
    /// (`CLAUDECODE` or `CLAUDE_CODE_SESSION_ID` is set). The app never reads env itself.
    fn agent_session_detected(&self) -> bool;
}

/// The caller's session could not be identified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IdentityError {
    NotFound(String),
}

impl fmt::Display for IdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for IdentityError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn caller(id: &str, kind: HolderKind, anchor: Option<ProcessIdentity>) -> CallerIdentity {
        CallerIdentity {
            session_id: SessionId(id.into()),
            label: "x".into(),
            kind,
            anchor,
            source: IdSourceKind::Flag,
        }
    }

    #[test]
    fn human_constructor_and_key_agree() {
        let shell = ProcessIdentity {
            pid: 50,
            start_ticks: 1,
            boot_id: "b".into(),
        };
        let human = CallerIdentity::human(1000, "pts/3", None, Some(shell.clone()));
        assert_eq!(human.session_id.0, "user:1000:pts/3");
        assert_eq!(human.label, "you@pts/3");
        assert_eq!(human.kind, HolderKind::Human);
        assert_eq!(human.anchor, Some(shell));
        assert_eq!(human.source, IdSourceKind::Human);
        assert_eq!(human.key(), SessionKey::Human { uid: 1000 });
        let named = CallerIdentity::human(0, "notty", Some("me".into()), None);
        assert_eq!(named.session_id.0, "user:0:notty");
        assert_eq!(named.label, "me");
        assert_eq!(named.key(), SessionKey::Human { uid: 0 });
    }

    #[test]
    fn env_snapshot_treats_empty_as_unset() {
        let env: EnvSnapshot = [("A", "1"), ("B", "")].into_iter().collect();
        assert_eq!(env.get("A"), Some("1"));
        assert_eq!(env.get("B"), None);
        assert_eq!(env.get("C"), None);
    }

    #[test]
    fn claude_env_is_either_variable() {
        let env = |pairs: &[(&str, &str)]| pairs.iter().copied().collect::<EnvSnapshot>();
        assert!(env(&[("CLAUDECODE", "1")]).has_claude_env());
        assert!(env(&[("CLAUDE_CODE_SESSION_ID", "x")]).has_claude_env());
        assert!(!env(&[("CLAUDECODE", "")]).has_claude_env());
        assert!(!env(&[("TIMESHARE_SESSION", "x")]).has_claude_env());
    }

    #[test]
    fn caller_key_human_parses_uid() {
        let human = caller("user:1000:pts/3", HolderKind::Human, None);
        assert_eq!(human.key(), SessionKey::Human { uid: 1000 });
    }

    #[test]
    fn caller_key_human_tty_with_slash_parses_uid() {
        let human = caller("user:1000:pts/3", HolderKind::Human, None);
        assert_eq!(human.key(), SessionKey::Human { uid: 1000 });
        let notty = caller("user:1000:notty", HolderKind::Human, None);
        assert_eq!(notty.key(), SessionKey::Human { uid: 1000 });
    }

    #[test]
    fn malformed_human_id_keys_by_id() {
        for id in ["user::pts/3", "user:abc:pts/3", "alice"] {
            let human = caller(id, HolderKind::Human, None);
            assert_eq!(human.key(), SessionKey::Id(SessionId(id.into())), "{id}");
        }
    }

    #[test]
    fn caller_key_agent_uses_anchor_or_id() {
        let anchor = ProcessIdentity {
            pid: 7,
            start_ticks: 9,
            boot_id: "b".into(),
        };
        let anchored = caller("s-1", HolderKind::Agent, Some(anchor));
        assert_eq!(
            anchored.key(),
            SessionKey::Anchor {
                pid: 7,
                start_ticks: 9,
                boot_id: "b".into()
            }
        );
        let bare = caller("s-1", HolderKind::Agent, None);
        assert_eq!(bare.key(), SessionKey::Id(SessionId("s-1".into())));
    }
}
