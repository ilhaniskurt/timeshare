//! `guard_command`: the `PreToolUse` hook for Bash refuses commands that launch a managed service.

use crate::deps::Deps;
use crate::error::AppError;
use std::path::Path;
use timeshare_domain::guard::{LaunchSignature, ServiceSignature, TokenPattern, guard_check};

/// The deny reason when `command`, run in `cwd`, launches a service of the project, or
/// `None` when it may run. It reads only the config: no session, no store and no lock,
/// because it runs before every Bash call. A missing or broken config allows everything.
pub fn guard_command(deps: &Deps, cwd: &Path, command: &str) -> Result<Option<String>, AppError> {
    let Ok(Some(config)) = deps.config.load_for_guard(cwd, &deps.runtimes) else {
        return Ok(None);
    };
    let root = &config.root;
    let mut sigs = Vec::new();
    for svc in config.services.values().filter(|s| s.enabled) {
        let from_runtime = deps
            .runtimes
            .get(&svc.runtime)
            .map_or_default(|r| r.launch_signatures(svc, root));
        let from_guard = svc.guard.iter().map(|pattern| LaunchSignature {
            prefix: vec![TokenPattern::Exact(
                root.join(pattern).to_string_lossy().into_owned(),
            )],
            workdir: None,
            dir_flags: Vec::new(),
            target_files: Vec::new(),
            target_extensions: Vec::new(),
            excluded_words: Vec::new(),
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
        format!("{service} is managed by timeshare. Use: timeshare up {service}")
    }))
}
