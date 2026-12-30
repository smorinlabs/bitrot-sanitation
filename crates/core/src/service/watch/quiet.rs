//! A continuous runner owns its own sample window. A restarted or competing
//! runner cannot inherit elapsed time from a stored timestamp.
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct SampleWindow {
    first: Option<Instant>,
    last: Option<(Instant, jiff::Timestamp)>,
    pub(super) generation: Option<(String, usize)>,
}

impl SampleWindow {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }
    pub(super) fn ready(&mut self, seconds: u32, wall: jiff::Timestamp) -> bool {
        self.sample(seconds, wall, Instant::now())
    }
    fn sample(&mut self, seconds: u32, wall: jiff::Timestamp, now: Instant) -> bool {
        if let Some((prev, ts)) = self.last
            && (now.duration_since(prev) > Duration::from_secs(3)
                || wall < ts
                || wall.as_millisecond() - ts.as_millisecond() > 3000)
        {
            self.first = None;
        }
        self.last = Some((now, wall));
        now.duration_since(*self.first.get_or_insert(now)) >= Duration::from_secs(seconds.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn watch_window_restarts_on_sleep_and_busy() {
        let mut w = SampleWindow::default();
        let t = Instant::now();
        let probe = |w: &mut SampleWindow, sec: i64, ticks: u64| {
            w.sample(
                2,
                jiff::Timestamp::from_second(sec).expect("time"),
                t + Duration::from_secs(ticks),
            )
        };
        assert!(!probe(&mut w, 0, 0));
        assert!(!probe(&mut w, 20, 2));
        w.clear();
        assert!(!probe(&mut w, 22, 4));
        assert!(probe(&mut w, 24, 6));
    }
}
