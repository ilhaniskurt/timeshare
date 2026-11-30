use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Milliseconds since the Unix epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Timestamp(pub u64);

impl Timestamp {
    /// The instant `since_epoch` after the Unix epoch, saturating at the maximum.
    pub fn from_unix(since_epoch: Duration) -> Self {
        Self(u64::try_from(since_epoch.as_millis()).unwrap_or(u64::MAX))
    }

    /// This instant moved forward by `d`, saturating at the maximum.
    #[must_use]
    pub fn plus(self, d: Duration) -> Self {
        let ms = u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        Self(self.0.saturating_add(ms))
    }

    /// Time elapsed since `earlier`; zero if `earlier` is later than `self`.
    pub fn since(self, earlier: Self) -> Duration {
        Duration::from_millis(self.0.saturating_sub(earlier.0))
    }
}

/// A time span for people, in whole minutes: `11h 20m`, `5m`, or `<1m`.
pub fn duration_text(d: Duration) -> String {
    let minutes = d.as_secs() / 60;
    match (minutes / 60, minutes % 60) {
        (0, 0) => "<1m".to_owned(),
        (0, m) => format!("{m}m"),
        (h, m) => format!("{h}h {m}m"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn duration_text_shows_hours_from_60_minutes() {
        assert_eq!(duration_text(Duration::from_secs(59)), "<1m");
        assert_eq!(duration_text(Duration::from_mins(1)), "1m");
        assert_eq!(duration_text(Duration::from_secs(59 * 60 + 59)), "59m");
        assert_eq!(duration_text(Duration::from_hours(1)), "1h 0m");
        assert_eq!(duration_text(Duration::from_mins(680)), "11h 20m");
    }

    #[test]
    fn timestamp_from_unix_counts_millis_and_saturates() {
        assert_eq!(
            Timestamp::from_unix(Duration::from_micros(2_500)),
            Timestamp(2)
        );
        assert_eq!(Timestamp::from_unix(Duration::MAX), Timestamp(u64::MAX));
    }

    #[test]
    fn timestamp_since_saturates() {
        assert_eq!(Timestamp(5).since(Timestamp(9)), Duration::ZERO);
    }

    #[test]
    fn timestamp_since_measures_forward_gap() {
        assert_eq!(Timestamp(9).since(Timestamp(5)), Duration::from_millis(4));
    }

    #[test]
    fn timestamp_plus_adds_millis_and_saturates() {
        assert_eq!(Timestamp(5).plus(Duration::from_secs(2)), Timestamp(2005));
        assert_eq!(
            Timestamp(u64::MAX - 1).plus(Duration::from_secs(1)),
            Timestamp(u64::MAX)
        );
    }
}
