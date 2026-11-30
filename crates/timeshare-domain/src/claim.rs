use crate::session::SessionKey;
use crate::time::Timestamp;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Longest allowed note, in chars.
const NOTE_MAX_CHARS: usize = 120;

/// A short trimmed message a holder leaves on a claim.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Note(String);

/// Why a note was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoteError {
    Empty,
    TooLong { len: usize },
}

impl fmt::Display for NoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "note is empty"),
            Self::TooLong { len } => {
                write!(f, "note is {len} chars; the limit is {NOTE_MAX_CHARS}")
            }
        }
    }
}

impl std::error::Error for NoteError {}

impl Note {
    /// Trims `text`; rejects empty text and text over 120 chars.
    pub fn new(text: &str) -> Result<Self, NoteError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(NoteError::Empty);
        }
        let len = text.chars().count();
        if len > NOTE_MAX_CHARS {
            return Err(NoteError::TooLong { len });
        }
        Ok(Self(text.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Note {
    type Error = NoteError;

    fn try_from(text: String) -> Result<Self, NoteError> {
        Self::new(&text)
    }
}

impl From<Note> for String {
    fn from(note: Note) -> Self {
        note.0
    }
}

/// One session's hold on an instance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub session: SessionKey,
    pub since: Timestamp,
    pub note: Option<Note>,
    pub mismatch: Option<Vec<String>>,
    pub event_cursor: u64,
    /// RSS of the service's process group when this claim joined a ready instance.
    /// Set only when telemetry is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rss_at_join: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestResult;

    #[test]
    fn claim_without_rss_at_join_still_reads() -> TestResult {
        let json = serde_json::json!({
            "session": {"Human": {"uid": 1000}},
            "since": 0,
            "note": null,
            "mismatch": null,
            "event_cursor": 3,
        });
        let claim: Claim = serde_json::from_value(json)?;
        assert_eq!(claim.rss_at_join, None);
        let written = serde_json::to_value(&claim)?;
        assert!(written.get("rss_at_join").is_none());
        Ok(())
    }

    #[test]
    fn note_accepts_120_chars() -> TestResult {
        let text = "a".repeat(120);
        assert_eq!(Note::new(&text)?.as_str(), text);
        Ok(())
    }

    #[test]
    fn note_rejects_121_chars() {
        assert_eq!(
            Note::new(&"a".repeat(121)),
            Err(NoteError::TooLong { len: 121 })
        );
    }

    #[test]
    fn note_counts_chars_not_bytes() -> TestResult {
        let text = "ü".repeat(120);
        assert!(text.len() > 120);
        assert_eq!(Note::new(&text)?.as_str(), text);
        assert_eq!(
            Note::new(&"ü".repeat(121)),
            Err(NoteError::TooLong { len: 121 })
        );
        Ok(())
    }

    #[test]
    fn note_trims_and_rejects_empty() -> TestResult {
        assert_eq!(Note::new("  hi \n")?.as_str(), "hi");
        assert_eq!(Note::new(""), Err(NoteError::Empty));
        assert_eq!(Note::new(" \t\n "), Err(NoteError::Empty));
        Ok(())
    }

    #[test]
    fn note_length_is_checked_after_trimming() {
        let text = format!("  {}  ", "a".repeat(120));
        assert!(Note::new(&text).is_ok());
    }

    #[test]
    fn note_deserialize_rejects_121_chars() -> TestResult {
        let json = format!("\"{}\"", "a".repeat(121));
        assert!(serde_json::from_str::<Note>(&json).is_err());
        assert!(serde_json::from_str::<Note>("\"  \"").is_err());
        let ok: Note = serde_json::from_str("\" hi \"")?;
        assert_eq!(ok.as_str(), "hi");
        Ok(())
    }

    #[test]
    fn note_serialises_as_a_bare_string() -> TestResult {
        let note = Note::new("hello")?;
        assert_eq!(serde_json::to_string(&note)?, "\"hello\"");
        Ok(())
    }

    #[test]
    fn note_errors_explain_themselves() {
        assert_eq!(NoteError::Empty.to_string(), "note is empty");
        assert_eq!(
            NoteError::TooLong { len: 130 }.to_string(),
            "note is 130 chars; the limit is 120"
        );
    }
}

#[cfg(test)]
mod properties {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn an_accepted_note_is_trimmed_and_within_the_limit(text in "\\PC{0,160}") {
            match Note::new(&text) {
                Ok(note) => {
                    prop_assert_eq!(note.as_str(), text.trim());
                    prop_assert!(!note.as_str().is_empty());
                    prop_assert!(note.as_str().chars().count() <= NOTE_MAX_CHARS);
                }
                Err(NoteError::Empty) => prop_assert!(text.trim().is_empty()),
                Err(NoteError::TooLong { len }) => {
                    prop_assert_eq!(len, text.trim().chars().count());
                    prop_assert!(len > NOTE_MAX_CHARS);
                }
            }
        }

        #[test]
        fn a_note_survives_a_serde_round_trip(text in "\\PC{1,120}") {
            if let Ok(note) = Note::new(&text) {
                let back = serde_json::to_string(&note)
                    .ok()
                    .and_then(|json| serde_json::from_str::<Note>(&json).ok());
                prop_assert_eq!(back, Some(note));
            }
        }
    }
}
