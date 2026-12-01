//! The confirmation prompt of the commands that change the user's setup.

use crate::term::block::{Block, INDENT};
use crate::term::live::drawing;
use crate::term::look::Look;
use crate::term::{Line, Tone};
use std::io::{BufRead, IsTerminal, Write};
use timeshare_app::error::AppError;

/// Asks whether to go ahead with `what`. `yes` skips the question. Without a terminal on
/// stdin nothing can answer, so that is `NeedsYes`. The default answer is No. `look` is the
/// look of stderr, where the question goes: a rich one styles it.
pub(super) fn confirm(what: &[String], yes: bool, look: &Look) -> Result<bool, AppError> {
    let stdin = std::io::stdin();
    let is_terminal = stdin.is_terminal();
    confirm_styled(
        what,
        (yes, is_terminal),
        &mut stdin.lock(),
        &mut std::io::stderr(),
        look,
    )
}

#[cfg(test)]
fn confirm_on(
    what: &[String],
    yes: bool,
    is_terminal: bool,
    input: &mut dyn BufRead,
    prompt: &mut dyn Write,
) -> Result<bool, AppError> {
    confirm_styled(what, (yes, is_terminal), input, prompt, &Look::PLAIN)
}

/// The question as text for `look`. A plain look gives `what` and `Continue? [y/N] ` as they
/// are. A rich one indents the lines, makes a line that ends in `:` bold and an indented line
/// dim, and the question bold.
fn question_text(what: &[String], look: &Look) -> String {
    if !look.rich {
        return format!("{}\nContinue? [y/N] ", what.join("\n"));
    }
    let mut block = Block::new();
    for line in what {
        let tone = if line.starts_with(char::is_whitespace) {
            Tone::Dim
        } else if line.ends_with(':') {
            Tone::Bold
        } else {
            Tone::Plain
        };
        let lead = line.len() - line.trim_start().len();
        block.wrapped_in(lead, Line::new().text(tone, line.trim()), 0);
    }
    let ask = Line::new().text(Tone::Bold, "Continue? [y/N] ");
    format!("{}\n\n{}", block.render(look), indent(&ask.render(look)))
}

fn indent(row: &str) -> String {
    format!("{}{row}", " ".repeat(INDENT))
}

fn confirm_styled(
    what: &[String],
    (yes, is_terminal): (bool, bool),
    input: &mut dyn BufRead,
    prompt: &mut dyn Write,
    look: &Look,
) -> Result<bool, AppError> {
    if yes {
        return Ok(true);
    }
    if !is_terminal {
        return Err(AppError::NeedsYes("rerun with --yes".into()));
    }
    debug_assert!(
        !drawing(),
        "a question while a live area is drawn breaks it"
    );
    let text = question_text(what, look);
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

    fn what() -> Vec<String> {
        vec![
            "timeshare will update:".to_owned(),
            "binary: cargo install".to_owned(),
            "  held by you".to_owned(),
        ]
    }

    const RICH: Look = Look {
        rich: true,
        color: true,
        width: 60,
    };

    #[test]
    fn a_plain_look_gives_the_question_as_it_always_was() {
        assert_eq!(
            question_text(&what(), &Look::PLAIN),
            "timeshare will update:\nbinary: cargo install\n  held by you\nContinue? [y/N] "
        );
    }

    #[test]
    fn a_rich_question_has_a_bold_title_a_dim_detail_and_a_bold_prompt() {
        crossterm::style::Colored::set_ansi_color_disabled(false);
        let text = question_text(&what(), &RICH);
        assert!(
            text.contains("  \x1b[1mtimeshare will update:\x1b[0m\n"),
            "{text:?}"
        );
        assert!(text.contains("  binary: cargo install\n"), "{text:?}");
        assert!(
            text.contains("\n    \x1b[2mheld by you\x1b[0m\n"),
            "{text:?}"
        );
        assert!(
            text.ends_with("  \x1b[1mContinue? [y/N] \x1b[0m"),
            "{text:?}"
        );
        assert!(text.contains("\n\n  \x1b[1mContinue"), "{text:?}");
    }

    #[test]
    fn a_rich_question_without_color_has_no_escape_and_still_reads_the_answer() -> TestResult {
        let look = Look {
            color: false,
            ..RICH
        };
        let mut prompt = Vec::new();
        let result = confirm_styled(
            &what(),
            (false, true),
            &mut "y\n".as_bytes(),
            &mut prompt,
            &look,
        );
        assert_eq!(result, Ok(true));
        let shown = String::from_utf8(prompt)?;
        assert!(!shown.contains('\x1b'), "{shown:?}");
        assert!(shown.ends_with("  Continue? [y/N] "), "{shown:?}");
        Ok(())
    }
}
