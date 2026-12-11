//! `note`: set or clear the note on the caller's claims.

use crate::deps::Deps;
use crate::error::AppError;
use crate::ports::session::CallerHint;
use crate::usecases::caller::{
    actor, check_services, emit, load_project, parse_note, touch_session,
};
use std::path::PathBuf;
use timeshare_domain::event::EventKind;
use timeshare_domain::ids::{ServiceName, VariantName};

/// What the caller asked `note` for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteRequest {
    pub cwd: PathBuf,
    pub hint: CallerHint,
    /// The services the note is for; every claim of the caller in the project when empty.
    pub services: Vec<ServiceName>,
    /// Only the claims on instances in this variant (a service is then needed).
    pub variant: Option<VariantName>,
    /// The note; `None` clears it.
    pub text: Option<String>,
}

/// Sets or clears the note on the caller's claims in the project of `req.cwd`. Without a
/// variant it reaches the claims on every instance of the named services.
///
/// Takes the project lock, and refreshes the caller's session under it, as `up` does.
pub fn note(deps: &Deps, req: &NoteRequest) -> Result<(), AppError> {
    let (services, variant) = (&req.services[..], req.variant.as_ref());
    if variant.is_some() && services.is_empty() {
        return Err(AppError::Usage("--variant needs a service".into()));
    }
    let note = parse_note(req.text.as_deref())?;
    let caller = deps.sessions.resolve(&req.hint)?;
    let key = caller.key();
    let (loaded, project) = load_project(deps, &req.cwd)?;
    check_services(&loaded, services)?;
    let _lock = deps.lock.project(&project)?;
    let now = deps.clock.now();
    touch_session(deps, &caller, now)?;
    let mut changed = false;
    for mut inst in deps.store.instances()? {
        let wanted = inst.key.project == project
            && (services.is_empty() || services.contains(&inst.key.service))
            && variant.is_none_or(|v| inst.key.variant.as_ref() == Some(v));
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
