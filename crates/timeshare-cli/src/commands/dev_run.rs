//! `timeshare __dev-up <project> <id>`: the detached starter of a dev run. It is blocking:
//! the starter runs the profile's `up` and writes every step into the record. Nobody reads
//! its stdio, and its exit code is that of the error.

use super::Ctx;
use super::up::up_error_text;
use crate::output::Done;
use timeshare_app::error::AppError;
use timeshare_app::usecases::dev_run::execute_dev_run;
use timeshare_domain::dev_run::{DevRunFailure, DevRunId};
use timeshare_domain::ids::{ProjectId, is_file_name};

pub(super) fn run(ctx: &Ctx, project: &str, id: &str) -> Done {
    let (project, id) = match parse(project, id) {
        Ok(ids) => ids,
        Err(e) => return ctx.emit_error(e),
    };
    let result = execute_dev_run(&ctx.deps, &project, &id, &failure_of);
    ctx.emit_with(&result, |()| String::new(), up_error_text)
}

/// The ids as typed on the command line: both name files in the state dir.
fn parse(project: &str, id: &str) -> Result<(ProjectId, DevRunId), AppError> {
    if !is_file_name(project) {
        return Err(AppError::Usage(format!(
            "{project:?} is not a valid project id"
        )));
    }
    let id = DevRunId::parse(id)
        .map_err(|e| AppError::Usage(format!("{:?} is not a valid dev run id", e.0)))?;
    Ok((ProjectId(project.to_owned()), id))
}

/// What the record keeps of a failed run: what `dev up` needs to show it as `up` would.
fn failure_of(e: &AppError) -> DevRunFailure {
    DevRunFailure {
        code: e.code().to_owned(),
        exit_code: e.exit_code(),
        message: e.to_string(),
        text: up_error_text(e),
        hint_commands: e.hint_commands(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use timeshare_app::testing::{TestResult, expect_err};
    use timeshare_domain::ids::{InstanceId, ServiceName};
    use timeshare_domain::resolution::{MismatchEntry, MismatchReport};

    #[test]
    fn a_failure_keeps_code_exit_code_text_and_hints() {
        let e = AppError::Unresolved {
            reports: vec![MismatchReport {
                service: ServiceName("api".into()),
                candidates: vec![MismatchEntry {
                    instance: InstanceId("demo.api.2.0".into()),
                    groups: vec!["deps".into()],
                    notes: Vec::new(),
                }],
            }],
            requested: vec![ServiceName("api".into())],
            variant: None,
            with_env: false,
        };

        let failure = failure_of(&e);

        assert_eq!(failure.code, "mismatch");
        assert_eq!(failure.exit_code, 10);
        assert_eq!(failure.message, e.to_string());
        assert_eq!(failure.text, up_error_text(&e));
        assert!(failure.text.contains("api: demo.api.2.0 differs in deps"));
        assert_eq!(
            failure.hint_commands,
            ["timeshare up api --shared", "timeshare up api --here"]
        );
    }

    #[test]
    fn the_ids_are_checked_as_file_names() -> TestResult {
        let (project, id) = parse("demo-0123abcd", "run-1")?;
        assert_eq!(
            (project.0.as_str(), id.0.as_str()),
            ("demo-0123abcd", "run-1")
        );
        for (project, id, noun) in [
            ("a/b", "run-1", "project id"),
            ("..", "run-1", "project id"),
            ("demo", "../x", "dev run id"),
            ("demo", "", "dev run id"),
        ] {
            let err = expect_err(parse(project, id))?;
            let AppError::Usage(message) = err else {
                return Err(format!("{err:?}").into());
            };
            assert!(
                message.ends_with(&format!("is not a valid {noun}")),
                "{message}"
            );
        }
        Ok(())
    }
}
