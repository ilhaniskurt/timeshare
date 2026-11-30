//! `note`: set or clear the note on the caller's claims.

use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::session::CallerHint;
use crate::usecases::caller::{
    actor, check_services, emit, load_project, parse_note, touch_session,
};
use std::path::Path;
use timeshare_domain::event::EventKind;
use timeshare_domain::ids::ServiceName;

/// Sets (`Some`) or clears (`None`) the note on the caller's claims in the project of
/// `cwd`. An empty `services` means every claim of the caller in the project.
///
/// Takes the project lock, and refreshes the caller's session under it, as `up` does.
pub fn note(
    deps: &Deps,
    cwd: &Path,
    hint: &CallerHint,
    services: &[ServiceName],
    text: Option<&str>,
) -> Result<(), AppError> {
    let note = parse_note(text)?;
    let caller = deps.sessions.resolve(hint)?;
    let key = caller.key();
    let (loaded, project) = load_project(deps, cwd)?;
    check_services(&loaded, services)?;
    let _lock = deps.lock.project(&project)?;
    let now = deps.clock.now();
    touch_session(deps, &caller, now)?;
    let mut changed = false;
    for mut inst in deps.store.instances()? {
        let wanted = inst.key.project == project
            && (services.is_empty() || services.contains(&inst.key.service));
        let Some(claim) = inst.holders.iter_mut().find(|c| c.session == key) else {
            continue;
        };
        if !wanted {
            continue;
        }
        claim.note.clone_from(&note);
        deps.store.put_instance(&inst)?;
        let kind = EventKind::NoteChanged {
            note: note.as_ref().map(|n| n.as_str().to_owned()),
        };
        emit(deps, &inst, Some(actor(&caller)), kind)?;
        changed = true;
    }
    if changed {
        Ok(())
    } else {
        Err(AppError::NotFound("no claim to annotate".into()))
    }
}
