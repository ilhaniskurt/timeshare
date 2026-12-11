//! `guard_command`: the `PreToolUse` hook for Bash refuses commands that launch a managed service.

use crate::deps::Deps;
use crate::error::AppError;
use crate::runtime::GuardFacts;
use std::path::Path;
use timeshare_domain::guard::{
    GuardShape, LaunchSignature, ServiceSignature, TokenPattern, guard_check,
};
use timeshare_domain::ids::{ServiceName, VariantName};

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
            reason: denial_text(service, config.variants.keys()),
            shape: hit.shape,
            service: hit.service,
        }
    }))
}

/// The text of a denial: use `up`, use a variant for other settings, else stop and report.
/// The lines are joined with `\n`; the hook puts them in a JSON string.
fn denial_text<'a>(service: &str, variants: impl Iterator<Item = &'a VariantName>) -> String {
    let names: Vec<&str> = variants.map(|v| v.0.as_str()).collect();
    let variants_here = if names.is_empty() {
        format!(
            "This project has no variant in timeshare.toml; a new name with env makes one: \
`timeshare up {service} --variant <new-name> --env KEY=VALUE`."
        )
    } else {
        format!(
            "`timeshare up {service} --variant <name>`. Variants here: {}. Other env: add \
`--env KEY=VALUE` (a new name makes an ad hoc variant).",
            names.join(", ")
        )
    };
    format!(
        "{service} is a dev service of this project. timeshare runs it for all sessions, so do \
not start it directly, through a wrapper script, with npx, or from the build output.\n\
- To use it: MCP tool `up` with services [\"{service}\"], or `timeshare up {service}`. It \
returns the URL.\n\
- For a separate instance with other settings (for example a test database):\n  \
{variants_here}\n\
- If neither does what you need, stop and report that to the user or to the agent that gave \
you this task. Do not start the service a different way."
    )
}
