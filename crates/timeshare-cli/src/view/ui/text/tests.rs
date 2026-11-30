use super::*;
use std::time::Duration;

#[test]
fn short_times_are_seconds_then_minutes_then_hours() {
    let cases = [
        (0, "0s"),
        (42, "42s"),
        (59, "59s"),
        (60, "1m"),
        (300, "5m"),
        (3_540, "59m"),
        (3_600, "1h 0m"),
        (72 * 60, "1h 12m"),
        (718 * 60, "11h 58m"),
    ];
    for (secs, text) in cases {
        assert_eq!(short(Duration::from_secs(secs)), text, "{secs} s");
    }
}

#[test]
fn a_time_left_reads_like_the_help_of_the_session() {
    use timeshare_app::usecases::project_view::TimeLeft;
    let m = |n| Duration::from_mins(n);
    assert_eq!(time_left(TimeLeft::HumanExpiry(m(718))), "11h 58m left");
    assert_eq!(time_left(TimeLeft::Hold(m(22))), "hold 22m left");
    assert_eq!(time_left(TimeLeft::Park(m(18))), "parks in 18m");
}

#[test]
fn the_clock_is_the_time_of_day_in_utc_like_events() {
    use timeshare_domain::time::Timestamp;
    assert_eq!(clock(Timestamp(14 * 3_600_000 + 2 * 60_000)), "14:02 UTC");
}
