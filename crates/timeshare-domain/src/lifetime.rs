use crate::time::Timestamp;
use std::time::Duration;

/// What to do with an instance after a holder check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LifetimeAction {
    Keep,
    StartLinger,
    CancelLinger,
    Stop,
}

/// Decides the next lifetime action from the holder count and the linger timer.
pub fn lifetime_step(
    linger_since: Option<Timestamp>,
    live_holders: usize,
    now: Timestamp,
    linger: Duration,
) -> LifetimeAction {
    match (live_holders, linger_since) {
        (0, None) if linger.is_zero() => LifetimeAction::Stop,
        (0, None) => LifetimeAction::StartLinger,
        (0, Some(since)) if now.since(since) >= linger => LifetimeAction::Stop,
        (0, Some(_)) => LifetimeAction::Keep,
        (_, Some(_)) => LifetimeAction::CancelLinger,
        #[expect(
            clippy::match_same_arms,
            reason = "one arm for each row of the lifetime table; a merge with the `(0, Some(_))` row hides the table"
        )]
        (_, None) => LifetimeAction::Keep,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestResult;

    const LINGER: Duration = Duration::from_secs(600);
    const T: Timestamp = Timestamp(1_000_000);

    #[test]
    fn no_holders_starts_linger() {
        assert_eq!(
            lifetime_step(None, 0, T, LINGER),
            LifetimeAction::StartLinger
        );
    }

    #[test]
    fn holder_during_linger_cancels() {
        assert_eq!(
            lifetime_step(Some(T), 1, T.plus(Duration::from_secs(5)), LINGER),
            LifetimeAction::CancelLinger
        );
    }

    #[test]
    fn linger_ends_after_duration() -> TestResult {
        assert_eq!(
            lifetime_step(Some(T), 0, T.plus(LINGER), LINGER),
            LifetimeAction::Stop
        );
        let just_before = LINGER
            .checked_sub(Duration::from_millis(1))
            .ok_or("the linger is shorter than 1 ms")?;
        assert_eq!(
            lifetime_step(Some(T), 0, T.plus(just_before), LINGER),
            LifetimeAction::Keep
        );
        Ok(())
    }

    #[test]
    fn holders_present_keep() {
        assert_eq!(lifetime_step(None, 2, T, LINGER), LifetimeAction::Keep);
    }

    #[test]
    fn zero_linger_stops_at_once() {
        assert_eq!(
            lifetime_step(None, 0, T, Duration::ZERO),
            LifetimeAction::Stop
        );
    }
}
