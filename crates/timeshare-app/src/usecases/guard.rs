//! `guard_command`: the `PreToolUse` hook for Bash refuses commands that launch a managed service.

use crate::deps::Deps;
use crate::error::AppError;
use crate::runtime::GuardFacts;
use std::path::Path;
use timeshare_domain::guard::{
    GuardShape, LaunchSignature, ServiceSignature, TokenPattern, guard_check,
};
use timeshare_domain::ids::ServiceName;

/// Why a command was denied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuardDenial {
    pub service: ServiceName,
    pub shape: GuardShape,
    /// The text shown to the agent.
    pub reason: String,
}

/// The denial when `command`, run in `cwd`, launches a service of the project, or
/// `None` when it may run. It reads only the config: no session, no store and no lock,
/// because it runs before every Bash call. A missing or broken config allows everything.
pub fn guard_command(
    deps: &Deps,
    cwd: &Path,
    command: &str,
) -> Result<Option<GuardDenial>, AppError> {
    let Ok(Some(loaded)) = deps.config.load_for_guard(cwd, &deps.runtimes) else {
        return Ok(None);
    };
    let config = &loaded.config;
    let root = &config.root;
    let no_facts = GuardFacts::default();
    let mut sigs = Vec::new();
    for svc in config.services.values().filter(|s| s.enabled) {
        let from_runtime = deps.runtimes.get(&svc.runtime).map_or_default(|r| {
            let facts = loaded.facts.get(&svc.name).unwrap_or(&no_facts);
            r.launch_signatures(svc, root, facts)
        });
        let from_guard = svc.guard.iter().map(|pattern| LaunchSignature {
            prefix: vec![TokenPattern::Exact(
                root.join(pattern).to_string_lossy().into_owned(),
            )],
            workdir: None,
            dir_flags: Vec::new(),
            target_files: Vec::new(),
            target_extensions: Vec::new(),
            excluded_words: Vec::new(),
            no_arguments: false,
            shape: GuardShape::Script,
        });
        sigs.extend(
            from_runtime
                .into_iter()
                .chain(from_guard)
                .map(|sig| ServiceSignature {
                    service: svc.name.clone(),
                    sig,
                }),
        );
    }
    Ok(guard_check(command, cwd, &sigs).map(|hit| {
        let service = &hit.service.0;
        GuardDenial {
            reason: format!("{service} is managed by timeshare. Use: timeshare up {service}"),
            shape: hit.shape,
            service: hit.service,
        }
    }))
}
