use std::time::{Duration, SystemTime, UNIX_EPOCH};
use timeshare_app::ports::clock::Clock;
use timeshare_domain::time::Timestamp;

/// The system wall clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        let since_epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO);
        Timestamp::from_unix(since_epoch)
    }

    fn sleep(&self, d: Duration) {
        std::thread::sleep(d);
    }
}
