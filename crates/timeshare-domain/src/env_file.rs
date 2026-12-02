//! The env file of a variant: `KEY=VALUE` lines. Pure, no I/O.

use std::collections::BTreeMap;
use std::fmt;

/// Why a line of an env file is not a pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvFileErrorKind {
    /// The line has no `=`.
    NoEquals,
    /// The text before the first `=` is not a shell name.
    BadKey,
}

/// A bad line of an env file. It holds the number of the line and never its text, because the
/// value may be a secret.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EnvFileError {
    /// Counted from 1.
    pub line: usize,
    pub kind: EnvFileErrorKind,
}

impl fmt::Display for EnvFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match self.kind {
            EnvFileErrorKind::NoEquals => "no `=` in the line",
            EnvFileErrorKind::BadKey => {
                "the key is not a name (letters, digits and `_`, not starting with a digit)"
            }
        };
        write!(f, "line {}: {what}", self.line)
    }
}

impl std::error::Error for EnvFileError {}

/// The pairs of an env file.
///
/// A line divides at the first `=`. The key is the text before it, with no trimming, and must
/// be a shell name. The value is the text after it, with no trimming; one pair of surrounding
/// double quotes is removed. Blank lines and lines that start with `#` (after white space)
/// are ignored. Nothing is expanded, and `export KEY=...` is a bad key. A later pair with the
/// same key replaces the earlier one.
pub fn parse_env_file(text: &str) -> Result<BTreeMap<String, String>, EnvFileError> {
    let mut pairs = BTreeMap::new();
    for (index, raw) in text.split('\n').enumerate() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let skipped = line.trim_start();
        if skipped.is_empty() || skipped.starts_with('#') {
            continue;
        }
        let at = |kind| EnvFileError {
            line: index + 1,
            kind,
        };
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| at(EnvFileErrorKind::NoEquals))?;
        if !is_shell_name(key) {
            return Err(at(EnvFileErrorKind::BadKey));
        }
        pairs.insert(key.to_owned(), unquote(value).to_owned());
    }
    Ok(pairs)
}

fn is_shell_name(key: &str) -> bool {
    let mut chars = key.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn unquote(value: &str) -> &str {
    value
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{TestResult, expect_err};
    use proptest::prelude::*;

    fn pairs(text: &str) -> TestResult<Vec<(String, String)>> {
        Ok(parse_env_file(text)
            .map_err(|e| e.to_string())?
            .into_iter()
            .collect())
    }

    fn pair(k: &str, v: &str) -> (String, String) {
        (k.to_owned(), v.to_owned())
    }

    #[test]
    fn parses_pairs() -> TestResult {
        assert_eq!(
            pairs("A=1\nB=x=y;z\n")?,
            [pair("A", "1"), pair("B", "x=y;z")]
        );
        Ok(())
    }

    #[test]
    fn ignores_blank_and_comment_lines() -> TestResult {
        assert_eq!(
            pairs("# top\n\n   \n  # indented\nA=1\n\t\n#B=2\n")?,
            [pair("A", "1")]
        );
        Ok(())
    }

    #[test]
    fn removes_one_pair_of_double_quotes() -> TestResult {
        assert_eq!(pairs("A=\"a b\"")?, [pair("A", "a b")]);
        assert_eq!(pairs("A=\"\"x\"\"")?, [pair("A", "\"x\"")]);
        assert_eq!(pairs("A=\"")?, [pair("A", "\"")]);
        assert_eq!(pairs("A=\"x")?, [pair("A", "\"x")]);
        assert_eq!(pairs("A=\"\"")?, [pair("A", "")]);
        Ok(())
    }

    #[test]
    fn nothing_is_expanded_or_trimmed() -> TestResult {
        assert_eq!(
            pairs("A= $HOME \nB='x'\nC=a # b\n")?,
            [pair("A", " $HOME "), pair("B", "'x'"), pair("C", "a # b")]
        );
        Ok(())
    }

    #[test]
    fn accepts_crlf() -> TestResult {
        assert_eq!(
            pairs("A=1\r\n\r\nB=\"2\"\r\nC=3\r")?,
            [pair("A", "1"), pair("B", "2"), pair("C", "3")]
        );
        Ok(())
    }

    #[test]
    fn empty_value_is_allowed() -> TestResult {
        assert_eq!(pairs("A=\nB=\"\"\n")?, [pair("A", ""), pair("B", "")]);
        Ok(())
    }

    #[test]
    fn a_later_pair_replaces_an_earlier_one() -> TestResult {
        assert_eq!(pairs("A=1\nA=2\n")?, [pair("A", "2")]);
        Ok(())
    }

    #[test]
    fn an_empty_text_has_no_pairs() -> TestResult {
        assert_eq!(pairs("")?, []);
        Ok(())
    }

    #[test]
    fn a_line_without_equals_is_an_error_with_its_line_number() -> TestResult {
        let err = expect_err(parse_env_file("A=1\n\nnot a pair\n"))?;
        assert_eq!(
            err,
            EnvFileError {
                line: 3,
                kind: EnvFileErrorKind::NoEquals
            }
        );
        Ok(())
    }

    #[test]
    fn key_must_be_a_shell_name() -> TestResult {
        for text in [
            "1A=x",
            "A B=x",
            "A =1",
            " A=1",
            "=x",
            "A-B=x",
            "export A=1",
            "Ä=x",
        ] {
            let err = expect_err(parse_env_file(text))?;
            assert_eq!(err.kind, EnvFileErrorKind::BadKey, "{text:?}");
            assert_eq!(err.line, 1, "{text:?}");
        }
        for text in ["_=x", "a1_B=x", "_1=x"] {
            assert_eq!(pairs(text)?.len(), 1, "{text:?}");
        }
        Ok(())
    }

    #[test]
    fn error_text_has_no_line_content() -> TestResult {
        let secret = "postgres://u:hunter2@db/x";
        for text in [format!("A=1\n{secret}\n"), format!("1A={secret}\n")] {
            let err = expect_err(parse_env_file(&text))?;
            let shown = err.to_string();
            assert!(
                shown.starts_with("line 2") || shown.starts_with("line 1"),
                "{shown}"
            );
            assert!(
                !shown.contains("hunter2") && !shown.contains("postgres"),
                "{shown}"
            );
            assert!(!format!("{err:?}").contains("hunter2"));
        }
        Ok(())
    }

    proptest! {
        #[test]
        fn never_panics(text in "\\PC{0,200}|[A-Za-z0-9_=\"#\r\n \t]{0,60}") {
            drop(parse_env_file(&text));
        }

        #[test]
        fn round_trip(map in proptest::collection::btree_map(
            "[A-Za-z_][A-Za-z0-9_]{0,8}",
            "[^\r\n]{0,20}",
            0..6,
        )) {
            prop_assume!(map.values().all(|v| !(v.len() >= 2 && v.starts_with('"') && v.ends_with('"'))));
            let text: String = map.iter().flat_map(|(k, v)| [k, "=", v, "\n"]).collect();
            prop_assert_eq!(parse_env_file(&text).map_err(|e| e.to_string()), Ok(map));
        }
    }
}
