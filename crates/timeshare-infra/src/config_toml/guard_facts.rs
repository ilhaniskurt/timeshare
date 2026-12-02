//! The facts that the Bash guard reads from the project's files: one small bounded read
//! for each service whose runtime names a script file. No git call, no process, no error.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use timeshare_app::config::ProjectConfig;
use timeshare_app::runtime::{GuardFacts, RuntimeRegistry, ScriptSource};
use timeshare_domain::ids::ServiceName;

/// A script file above this size is ignored.
const MAX_SCRIPT_FILE: u64 = 1 << 20;

/// The facts of every enabled service whose runtime has a script file.
pub(super) fn guard_facts(
    config: &ProjectConfig,
    registry: &RuntimeRegistry,
) -> BTreeMap<ServiceName, GuardFacts> {
    config
        .services
        .values()
        .filter(|svc| svc.enabled)
        .filter_map(|svc| {
            let source = registry
                .get(&svc.runtime)?
                .script_source(svc, &config.root)?;
            let facts = GuardFacts {
                script_body: script_body(&source),
            };
            Some((svc.name.clone(), facts))
        })
        .collect()
}

/// The text of `source.script` in the `scripts` object of the file, or `None` for anything
/// that is not a small regular JSON file with a string there.
fn script_body(source: &ScriptSource) -> Option<String> {
    // A named pipe would block `File::open`, so the kind is checked first.
    let meta = fs::metadata(&source.file).ok()?;
    if !meta.is_file() || meta.len() > MAX_SCRIPT_FILE {
        return None;
    }
    let mut text = Vec::new();
    File::open(&source.file)
        .ok()?
        .take(MAX_SCRIPT_FILE + 1)
        .read_to_end(&mut text)
        .ok()?;
    if u64::try_from(text.len()).ok()? > MAX_SCRIPT_FILE {
        return None;
    }
    let json: serde_json::Value = serde_json::from_slice(&text).ok()?;
    let body = json.get("scripts")?.get(&source.script)?.as_str()?;
    Some(body.to_owned())
}
