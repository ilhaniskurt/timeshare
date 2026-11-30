//! The confirmation prompt of the commands that change the user's setup.

use std::io::{BufRead, IsTerminal, Write};
use timeshare_app::error::AppError;

/// Asks whether to go ahead with `what`. `yes` skips the question. Without a terminal on
/// stdin nothing can answer, so that is `NeedsYes`. The default answer is No.
pub(super) fn confirm(what: &[String], yes: bool) -> Result<bool, AppError> {
    let stdin = std::io::stdin();
    let is_terminal = stdin.is_terminal();
    confirm_on(
        what,
        yes,
        is_terminal,
        &mut stdin.lock(),
        &mut std::io::stderr(),
    )
}

fn confirm_on(
    what: &[String],
    yes: bool,
    is_terminal: bool,
    input: &mut dyn BufRead,
    prompt: &mut dyn Write,
) -> Result<bool, AppError> {
    if yes {
        return Ok(true);
    }
    if !is_terminal {
        return Err(AppError::NeedsYes("rerun with --yes".into()));
    }
    let mut text = what.join("\n");
    text.push_str("\nContinue? [y/N] ");
    let asked = prompt
        .write_all(text.as_bytes())
        .and_then(|()| prompt.flush());
    asked.map_err(|e| AppError::Internal(format!("cannot write the prompt: {e}")))?;
    let mut answer = String::new();
    input
        .read_line(&mut answer)
        .map_err(|e| AppError::Internal(format!("cannot read the answer: {e}")))?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes" | "Yes" | "YES"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use timeshare_app::testing::TestResult;

    #[track_caller]
    fn ask(
        yes: bool,
        is_terminal: bool,
        answer: &str,
    ) -> TestResult<(Result<bool, AppError>, String)> {
        let mut prompt = Vec::new();
        let result = confirm_on(
            &["claude plugin install x".to_owned()],
            yes,
            is_terminal,
            &mut answer.as_bytes(),
            &mut prompt,
        );
        Ok((result, String::from_utf8(prompt)?))
    }

    #[test]
    fn yes_skips_the_question() -> TestResult {
        let (result, prompt) = ask(true, false, "")?;
        assert_eq!(result, Ok(true));
        assert_eq!(prompt, "");
        Ok(())
    }

    #[test]
    fn no_terminal_needs_yes() -> TestResult {
        let (result, prompt) = ask(false, false, "y\n")?;
        assert_eq!(result, Err(AppError::NeedsYes("rerun with --yes".into())));
        assert_eq!(prompt, "");
        Ok(())
    }

    #[test]
    fn terminal_asks_and_reads_the_answer() -> TestResult {
        for (answer, expected) in [
            ("y\n", true),
            ("Y\n", true),
            ("yes\n", true),
            ("n\n", false),
            ("\n", false),
            ("", false),
            ("maybe\n", false),
        ] {
            let (result, prompt) = ask(false, true, answer)?;
            assert_eq!(result, Ok(expected), "{answer:?}");
            assert_eq!(prompt, "claude plugin install x\nContinue? [y/N] ");
        }
        Ok(())
    }
}
