//! The one error type use cases return, with its exit code and JSON code.

use crate::ports::config::ConfigError;
use crate::ports::fingerprint::FingerprintError;
use crate::ports::git::GitError;
use crate::ports::install::InstallError;
use crate::ports::lock::LockError;
use crate::ports::process::{SignalError, SpawnError};
use crate::ports::session::IdentityError;
use crate::ports::store::StoreError;
use crate::runtime::RuntimeError;
use crate::usecases::events::clock_text;
use serde::Serialize;
use std::fmt;
use timeshare_domain::capability::TakeRefusal;
use timeshare_domain::capacity::{CapacityRefusal, CapacityScope};
use timeshare_domain::ids::{
    CapabilityName, IdError, InstanceId, ServiceName, VariantName, VariantNameError,
};
use timeshare_domain::instance::{ReadinessOutcome, TransitionError};
use timeshare_domain::resolution::MismatchReport;
use timeshare_domain::time::Timestamp;

/// A dependency whose claim a failed `up` removed again. The instance keeps running.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Released {
    pub service: ServiceName,
    pub instance: InstanceId,
    /// When the instance stops if no session joins it; `None` while another session holds it.
    pub stops_at: Option<Timestamp>,
    /// The instance failed itself (its child exited): it does not stay up. Not in the JSON.
    #[serde(skip)]
    pub failed: bool,
}

impl Released {
    /// `api stays up until 13:05 unless a session joins it`, why it stays up, or
    /// `api released` for an instance that failed itself.
    pub fn line(&self) -> String {
        if self.failed {
            return format!("{} released", self.service.0);
        }
        match self.stops_at {
            Some(at) => format!(
                "{} stays up until {} unless a session joins it",
                self.service.0,
                clock_text(at)
            ),
            None => format!("{} stays up: other sessions hold it", self.service.0),
        }
    }
}

/// Why a use case failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppError {
    /// Argument-level error, such as a hold that is too long.
    Usage(String),
    Config(ConfigError),
    /// `requested` are the services the caller named; other reports are dependencies.
    /// `variant` is the variant the call named, and `with_env` whether it gave `--env`
    /// pairs (the hint commands name them, never their values).
    Unresolved {
        reports: Vec<MismatchReport>,
        requested: Vec<ServiceName>,
        variant: Option<VariantName>,
        with_env: bool,
    },
    Capacity {
        service: ServiceName,
        refusal: CapacityRefusal,
    },
    /// `service` asked for `cap` with `--take`.
    TakeRefused {
        service: ServiceName,
        cap: CapabilityName,
        refusal: TakeRefusal,
    },
    Forbidden(String),
    /// `released` are the dependencies that this `up` added only for the services that did
    /// not come up, and whose claim it removed again.
    Readiness {
        service: ServiceName,
        outcome: ReadinessOutcome,
        log_tail: Vec<String>,
        released: Vec<Released>,
    },
    NoIdentity(String),
    /// A `dev` command in an agent session; `instead` is the `timeshare` command that an
    /// agent uses in its place.
    AgentSession {
        instead: &'static str,
    },
    NotFound(String),
    /// `up` asked for `--env` values that the running instance of `service` in `variant`
    /// does not have. Nothing was started.
    EnvMismatch {
        service: ServiceName,
        variant: VariantName,
    },
    /// The instance slot is still stopping; the caller may retry soon.
    Busy(String),
    Internal(String),
    /// The caller cancelled an `up` that was running.
    Cancelled,
    /// A state file has a schema above this binary's (`found` > `ours`: written by a newer
    /// timeshare), or an older instance record could not be replaced (`found` < `ours`: an
    /// older timeshare may still run the instance).
    StateSchema {
        found: u32,
        ours: u32,
    },
    /// cargo, claude or the release download failed.
    External {
        tool: String,
        message: String,
    },
    /// `update` cannot tell how this binary was installed.
    UnknownInstall(String),
    /// No terminal to confirm on, and no `--yes`.
    NeedsYes(String),
    /// The plugin is installed from another source.
    SourceConflict(String),
}

impl AppError {
    /// The process exit code (README table).
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Internal(_) | Self::Cancelled => 1,
            Self::Usage(_) => 2,
            Self::Config(_) => 3,
            Self::Unresolved { .. } | Self::EnvMismatch { .. } => 10,
            Self::Capacity { .. } => 11,
            Self::TakeRefused { .. } => 12,
            Self::Forbidden(_) => 13,
            Self::Readiness { .. } => 14,
            Self::NoIdentity(_) => 15,
            Self::AgentSession { .. } => 16,
            Self::NotFound(_) => 17,
            Self::Busy(_) => 18,
            Self::StateSchema { .. } => 19,
            Self::External { .. } => 20,
            Self::UnknownInstall(_) => 21,
            Self::NeedsYes(_) => 22,
            Self::SourceConflict(_) => 23,
        }
    }

    /// The `snake_case` `code` of the JSON envelope.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Internal(_) => "internal",
            Self::Cancelled => "cancelled",
            Self::Usage(_) => "usage",
            Self::Config(_) => "config_error",
            Self::Unresolved { .. } | Self::EnvMismatch { .. } => "mismatch",
            Self::Capacity { .. } => "capacity_refused",
            Self::TakeRefused { .. } => "take_refused",
            Self::Forbidden(_) => "forbidden",
            Self::Readiness { .. } => "readiness_failed",
            Self::NoIdentity(_) => "no_identity",
            Self::AgentSession { .. } => "agent_session",
            Self::NotFound(_) => "not_found",
            Self::Busy(_) => "busy",
            Self::StateSchema { .. } => "state_schema",
            Self::External { .. } => "external_failed",
            Self::UnknownInstall(_) => "unknown_install",
            Self::NeedsYes(_) => "needs_yes",
            Self::SourceConflict(_) => "source_conflict",
        }
    }

    /// The static `code` that spells `code`, for a code that was stored as text. A code that
    /// no variant has is `internal`.
    pub fn static_code(code: &str) -> &'static str {
        const CODES: [&str; 18] = [
            "internal",
            "cancelled",
            "usage",
            "config_error",
            "mismatch",
            "capacity_refused",
            "take_refused",
            "forbidden",
            "readiness_failed",
            "no_identity",
            "agent_session",
            "not_found",
            "busy",
            "state_schema",
            "external_failed",
            "unknown_install",
            "needs_yes",
            "source_conflict",
        ];
        CODES
            .into_iter()
            .find(|known| *known == code)
            .unwrap_or("internal")
    }

    /// Commands that would get past this error, without duplicates, in report order.
    pub fn hint_commands(&self) -> Vec<String> {
        if let Self::AgentSession { instead } = self {
            return vec![format!("timeshare {instead}")];
        }
        if let Self::TakeRefused {
            service,
            cap,
            refusal,
        } = self
        {
            let take = |from: &InstanceId| {
                format!(
                    "timeshare up {} --take {} --from {}",
                    service.0, cap.0, from.0
                )
            };
            return match refusal {
                TakeRefusal::LimitReached { holders } => holders.iter().map(take).collect(),
                TakeRefusal::NeedsForce { instance, .. } => {
                    vec![format!("{} --force", take(instance))]
                }
                TakeRefusal::HumanHeld { .. } => Vec::new(),
            };
        }
        if let Self::EnvMismatch { service, variant } = self {
            return vec![
                format!("timeshare stop {} --variant {}", service.0, variant.0),
                format!("timeshare up {} --variant <other-name> --env …", service.0),
            ];
        }
        let Self::Unresolved {
            reports,
            requested,
            variant,
            with_env,
        } = self
        else {
            return Vec::new();
        };
        // The pairs belong to the services the call names: a dependency gets the variant only.
        let call = |named: bool| {
            let mut tail = variant
                .as_ref()
                .map_or_else(String::new, |v| format!(" --variant {}", v.0));
            if *with_env && named {
                tail.push_str(" --env …");
            }
            tail
        };
        let named: Vec<&str> = requested.iter().map(|s| s.0.as_str()).collect();
        let mut hints: Vec<String> = Vec::new();
        for r in reports {
            let svc = &r.service.0;
            let asked = requested.contains(&r.service);
            let first = if asked {
                format!("timeshare up {svc} --shared{}", call(true))
            } else {
                format!(
                    "timeshare up {} --shared-deps{}",
                    named.join(" "),
                    call(true)
                )
            };
            push_unique(&mut hints, first);
            push_unique(
                &mut hints,
                format!("timeshare up {svc} --here{}", call(asked)),
            );
        }
        hints
    }
}

/// Appends `item` unless `list` has it already.
fn push_unique(list: &mut Vec<String>, item: String) {
    if !list.contains(&item) {
        list.push(item);
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("cancelled"),
            Self::Usage(m)
            | Self::Forbidden(m)
            | Self::NoIdentity(m)
            | Self::NotFound(m)
            | Self::Busy(m)
            | Self::UnknownInstall(m)
            | Self::NeedsYes(m)
            | Self::SourceConflict(m)
            | Self::Internal(m) => f.write_str(m),
            Self::StateSchema { found, ours } if found > ours => write!(
                f,
                "state files have schema {found}, written by a newer timeshare; this one uses schema {ours}; run timeshare update, or restart the session that runs this older binary"
            ),
            Self::StateSchema { found, ours } => write!(
                f,
                "an instance started by an older timeshare (state schema {found}; this one uses schema {ours}) is still recorded; end it with `timeshare stop <service>`, and `timeshare sweep` removes the record once the instance has ended"
            ),
            Self::External { tool, message } => write!(f, "{tool}: {message}"),
            Self::Config(e) => write!(f, "config error: {e}"),
            Self::Unresolved { reports, .. } => {
                let names: Vec<&str> = reports.iter().map(|r| r.service.0.as_str()).collect();
                write!(
                    f,
                    "running instances differ from this checkout: {}",
                    names.join(", ")
                )
            }
            Self::EnvMismatch { service, variant } => write!(
                f,
                "variant {} of {} runs with other --env values",
                variant.0, service.0
            ),
            Self::Capacity { service, refusal } => match refusal.scope {
                CapacityScope::Service => write!(
                    f,
                    "{}: max_instances reached and every instance has a live holder ({} running)",
                    service.0,
                    refusal.instances.len()
                ),
                CapacityScope::Global => write!(
                    f,
                    "every one of the {} instances across all projects (global max_instances) \
                     has a live holder",
                    refusal.instances.len()
                ),
            },
            Self::TakeRefused { refusal, .. } => match refusal {
                TakeRefusal::LimitReached { .. } => {
                    f.write_str("capability limit reached and no slot can be taken")
                }
                TakeRefusal::HumanHeld { instance } => {
                    write!(f, "{} is held by a human", instance.0)
                }
                TakeRefusal::NeedsForce { instance, .. } => {
                    write!(f, "{} has other holders; use --force", instance.0)
                }
            },
            Self::Readiness {
                service,
                outcome,
                released,
                ..
            } => {
                write!(
                    f,
                    "{} did not become ready: {}",
                    service.0,
                    outcome_text(*outcome)
                )?;
                released
                    .iter()
                    .try_for_each(|r| write!(f, "\n{}", r.line()))
            }
            Self::AgentSession { instead } => write!(
                f,
                "this command is for humans; in an agent session use `timeshare {instead}`"
            ),
        }
    }
}

fn outcome_text(outcome: ReadinessOutcome) -> String {
    match outcome {
        ReadinessOutcome::Answered => "answered".into(),
        ReadinessOutcome::Listening => "listening but not answering".into(),
        ReadinessOutcome::TimedOut => "timed out".into(),
        ReadinessOutcome::Exited { code: Some(n) } => format!("exited with code {n}"),
        ReadinessOutcome::Exited { code: None } => "exited".into(),
    }
}

impl std::error::Error for AppError {}

impl From<ConfigError> for AppError {
    fn from(e: ConfigError) -> Self {
        Self::Config(e)
    }
}

impl From<IdError> for AppError {
    fn from(e: IdError) -> Self {
        Self::Usage(e.to_string())
    }
}

impl From<VariantNameError> for AppError {
    fn from(e: VariantNameError) -> Self {
        Self::Usage(e.to_string())
    }
}

impl From<RuntimeError> for AppError {
    fn from(e: RuntimeError) -> Self {
        Self::Config(ConfigError::message(e.to_string()))
    }
}

impl From<StoreError> for AppError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::Schema { found, ours } => Self::StateSchema { found, ours },
            StoreError::Io(m) => Self::Internal(m),
        }
    }
}

impl From<InstallError> for AppError {
    fn from(e: InstallError) -> Self {
        match e {
            InstallError::Tool { tool, message } => Self::External { tool, message },
            InstallError::Parse(message) => Self::External {
                tool: "timeshare".into(),
                message,
            },
            InstallError::Io(m) => Self::Internal(m),
            InstallError::NotFound(m) => Self::UnknownInstall(m),
        }
    }
}

impl From<IdentityError> for AppError {
    fn from(e: IdentityError) -> Self {
        Self::NoIdentity(e.to_string())
    }
}

macro_rules! internal_from {
    ($($t:ty),*) => {
        $(impl From<$t> for AppError {
            fn from(e: $t) -> Self {
                AppError::Internal(e.to_string())
            }
        })*
    };
}

internal_from!(
    LockError,
    SpawnError,
    SignalError,
    GitError,
    FingerprintError,
    TransitionError
);

#[cfg(test)]
mod tests {
    use super::*;
    use timeshare_domain::ids::InstanceId;

    fn svc() -> ServiceName {
        ServiceName("web".into())
    }

    #[test]
    fn app_error_exit_codes_match_table() {
        let cases = [
            (AppError::Internal("x".into()), 1, "internal"),
            (AppError::Cancelled, 1, "cancelled"),
            (AppError::Usage("x".into()), 2, "usage"),
            (
                AppError::Config(ConfigError::message("x".into())),
                3,
                "config_error",
            ),
            (
                AppError::Unresolved {
                    reports: Vec::new(),
                    requested: Vec::new(),
                    variant: None,
                    with_env: false,
                },
                10,
                "mismatch",
            ),
            (
                AppError::Capacity {
                    service: svc(),
                    refusal: CapacityRefusal {
                        scope: CapacityScope::Service,
                        instances: Vec::new(),
                    },
                },
                11,
                "capacity_refused",
            ),
            (
                refused(TakeRefusal::HumanHeld {
                    instance: InstanceId("i".into()),
                }),
                12,
                "take_refused",
            ),
            (AppError::Forbidden("x".into()), 13, "forbidden"),
            (
                AppError::Readiness {
                    service: svc(),
                    outcome: ReadinessOutcome::TimedOut,
                    log_tail: Vec::new(),
                    released: Vec::new(),
                },
                14,
                "readiness_failed",
            ),
            (AppError::NoIdentity("x".into()), 15, "no_identity"),
            (
                AppError::AgentSession { instead: "up" },
                16,
                "agent_session",
            ),
            (AppError::NotFound("x".into()), 17, "not_found"),
            (AppError::Busy("x".into()), 18, "busy"),
            (
                AppError::StateSchema { found: 9, ours: 1 },
                19,
                "state_schema",
            ),
            (
                AppError::External {
                    tool: "cargo".into(),
                    message: "x".into(),
                },
                20,
                "external_failed",
            ),
            (AppError::UnknownInstall("x".into()), 21, "unknown_install"),
            (AppError::NeedsYes("x".into()), 22, "needs_yes"),
            (AppError::SourceConflict("x".into()), 23, "source_conflict"),
        ];
        for (err, exit, code) in cases {
            assert_eq!((err.exit_code(), err.code()), (exit, code), "{err:?}");
            assert_eq!(AppError::static_code(code), err.code(), "{err:?}");
        }
        assert_eq!(AppError::static_code("no such code"), "internal");
    }

    #[test]
    fn env_mismatch_is_a_mismatch_that_names_no_value() {
        let err = AppError::EnvMismatch {
            service: svc(),
            variant: VariantName("load".into()),
        };
        assert_eq!((err.exit_code(), err.code()), (10, "mismatch"));
        assert_eq!(AppError::static_code(err.code()), "mismatch");
        assert_eq!(
            err.to_string(),
            "variant load of web runs with other --env values"
        );
        assert_eq!(
            err.hint_commands(),
            vec![
                "timeshare stop web --variant load",
                "timeshare up web --variant <other-name> --env …"
            ]
        );
    }

    fn report(name: &str) -> MismatchReport {
        MismatchReport {
            service: ServiceName(name.into()),
            candidates: Vec::new(),
        }
    }

    #[test]
    fn unresolved_hints_shared_and_here_per_service() {
        let err = AppError::Unresolved {
            reports: vec![report("web")],
            requested: vec![svc()],
            variant: None,
            with_env: false,
        };
        assert_eq!(
            err.hint_commands(),
            vec!["timeshare up web --shared", "timeshare up web --here"]
        );
        assert_eq!(
            AppError::AgentSession { instead: "leave" }.hint_commands(),
            vec!["timeshare leave"]
        );
        assert_eq!(
            AppError::AgentSession { instead: "up" }.to_string(),
            "this command is for humans; in an agent session use `timeshare up`"
        );
    }

    #[test]
    fn unresolved_dependency_hints_shared_deps() {
        let err = AppError::Unresolved {
            reports: vec![report("api"), report("db"), report("web")],
            requested: vec![svc(), ServiceName("admin".into())],
            variant: None,
            with_env: false,
        };
        assert_eq!(
            err.hint_commands(),
            vec![
                "timeshare up web admin --shared-deps",
                "timeshare up api --here",
                "timeshare up db --here",
                "timeshare up web --shared",
                "timeshare up web --here",
            ]
        );
    }

    #[test]
    fn unresolved_hints_carry_the_variant_of_the_call() {
        let err = AppError::Unresolved {
            reports: vec![report("web")],
            requested: vec![svc()],
            variant: Some(VariantName("testdb".into())),
            with_env: false,
        };
        assert_eq!(
            err.hint_commands(),
            vec![
                "timeshare up web --shared --variant testdb",
                "timeshare up web --here --variant testdb"
            ]
        );
    }

    #[test]
    fn unresolved_hints_of_a_call_with_env_pairs_name_no_value() {
        let err = AppError::Unresolved {
            reports: vec![report("api"), report("web")],
            requested: vec![svc()],
            variant: Some(VariantName("testdb".into())),
            with_env: true,
        };
        assert_eq!(
            err.hint_commands(),
            vec![
                "timeshare up web --shared-deps --variant testdb --env …",
                "timeshare up api --here --variant testdb",
                "timeshare up web --shared --variant testdb --env …",
                "timeshare up web --here --variant testdb --env …",
            ],
            "the pairs belong to the services the call names, not to a dependency"
        );
    }

    fn refused(refusal: TakeRefusal) -> AppError {
        AppError::TakeRefused {
            service: svc(),
            cap: CapabilityName("pay".into()),
            refusal,
        }
    }

    #[test]
    fn take_refused_hints_take_from_each_holder() {
        let err = refused(TakeRefusal::LimitReached {
            holders: vec![
                InstanceId("a.web.1.0".into()),
                InstanceId("a.web.2.0".into()),
            ],
        });
        assert_eq!(
            err.hint_commands(),
            vec![
                "timeshare up web --take pay --from a.web.1.0",
                "timeshare up web --take pay --from a.web.2.0",
            ]
        );
        let human = refused(TakeRefusal::HumanHeld {
            instance: InstanceId("a.web.1.0".into()),
        });
        assert_eq!(human.hint_commands(), Vec::<String>::new());
        let force = refused(TakeRefusal::NeedsForce {
            instance: InstanceId("a.web.1.0".into()),
            others: Vec::new(),
        });
        assert_eq!(
            force.hint_commands(),
            vec!["timeshare up web --take pay --from a.web.1.0 --force"]
        );
    }

    #[test]
    fn readiness_message_is_readable() {
        let err = AppError::Readiness {
            service: svc(),
            outcome: ReadinessOutcome::Exited { code: Some(3) },
            log_tail: Vec::new(),
            released: Vec::new(),
        };
        assert_eq!(
            err.to_string(),
            "web did not become ready: exited with code 3"
        );
    }

    #[test]
    fn readiness_message_has_a_line_for_each_released_dependency() {
        let released = |service: &str, stops_at| Released {
            service: ServiceName(service.into()),
            instance: InstanceId(format!("demo.{service}.0")),
            stops_at,
            failed: false,
        };
        let err = AppError::Readiness {
            service: svc(),
            outcome: ReadinessOutcome::TimedOut,
            log_tail: Vec::new(),
            released: vec![
                released("api", Some(Timestamp((13 * 60 + 5) * 60_000))),
                released("db", None),
                Released {
                    failed: true,
                    ..released("cache", None)
                },
            ],
        };
        assert_eq!(
            err.to_string(),
            "web did not become ready: timed out\n\
             api stays up until 13:05 UTC unless a session joins it\n\
             db stays up: other sessions hold it\n\
             cache released"
        );
    }

    #[test]
    fn new_codes() {
        for (e, n, c) in [
            (
                AppError::StateSchema { found: 2, ours: 1 },
                19,
                "state_schema",
            ),
            (
                AppError::External {
                    tool: "cargo".into(),
                    message: "x".into(),
                },
                20,
                "external_failed",
            ),
            (AppError::UnknownInstall("x".into()), 21, "unknown_install"),
            (AppError::NeedsYes("x".into()), 22, "needs_yes"),
            (AppError::SourceConflict("x".into()), 23, "source_conflict"),
        ] {
            assert_eq!((e.exit_code(), e.code()), (n, c));
        }
    }

    #[test]
    fn store_schema_maps_to_state_schema() {
        assert_eq!(
            AppError::from(StoreError::Schema { found: 2, ours: 1 }).exit_code(),
            19
        );
    }

    #[test]
    fn state_schema_text_of_a_newer_file_names_both_versions_and_the_fix() {
        let t = AppError::StateSchema { found: 2, ours: 1 }.to_string();
        assert!(t.contains("schema 2") && t.contains("schema 1"), "{t}");
        assert!(t.contains("newer timeshare"), "{t}");
        assert!(
            t.contains("timeshare update") && t.contains("restart the session"),
            "{t}"
        );
        assert!(!t.contains("sweep"), "{t}");
    }

    #[test]
    fn state_schema_text_of_an_older_instance_names_both_versions_and_the_fix() {
        let t = AppError::StateSchema { found: 1, ours: 2 }.to_string();
        assert!(t.contains("schema 1") && t.contains("schema 2"), "{t}");
        assert!(
            t.contains("older timeshare") && t.contains("still recorded"),
            "{t}"
        );
        assert!(
            t.contains("`timeshare stop <service>`")
                && t.contains("`timeshare sweep` removes the record once the instance has ended"),
            "{t}"
        );
        assert!(
            !t.contains("kill") && !t.contains("binary that started it"),
            "{t}"
        );
        assert!(!t.contains("restart the session"), "{t}");
    }

    #[test]
    fn install_errors_map_to_exit_codes() {
        let tool = InstallError::Tool {
            tool: "cargo".into(),
            message: "x".into(),
        };
        assert_eq!(AppError::from(tool).exit_code(), 20);
        assert_eq!(
            AppError::from(InstallError::Parse("x".into())).exit_code(),
            20
        );
        assert_eq!(AppError::from(InstallError::Io("x".into())).exit_code(), 1);
        assert_eq!(
            AppError::from(InstallError::NotFound("x".into())).exit_code(),
            21
        );
    }

    #[test]
    fn port_errors_map_to_internal_config_or_identity() {
        assert_eq!(
            AppError::from(StoreError::Schema { found: 2, ours: 1 }).exit_code(),
            19
        );
        let unsafe_id = AppError::from(IdError("../x".into()));
        assert_eq!((unsafe_id.exit_code(), unsafe_id.code()), (2, "usage"));
        assert_eq!(
            AppError::from(RuntimeError::Invalid {
                service: ServiceName("api".into()),
                key: None,
                message: "x".into(),
            })
            .exit_code(),
            3
        );
        assert_eq!(
            AppError::from(IdentityError::NotFound("x".into())).exit_code(),
            15
        );
    }
}
