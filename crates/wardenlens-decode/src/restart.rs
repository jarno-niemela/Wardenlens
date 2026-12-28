//! The wait before a decoder is started again.

use std::time::Duration;

const FIRST: Duration = Duration::from_secs(1);
const LONGEST: Duration = Duration::from_secs(60);
/// Frames for this long make the next wait short again.
const HEALTHY: Duration = Duration::from_secs(60);

/// 1 s, doubling to 60 s; 1 s again after 60 s of frames.
#[derive(Debug)]
pub(crate) struct RestartDelay {
    next: Duration,
}

impl RestartDelay {
    pub(crate) const fn new() -> Self {
        Self { next: FIRST }
    }

    /// The wait after a session that gave frames for `frames_for`.
    pub(crate) fn after(&mut self, frames_for: Duration) -> Duration {
        if frames_for >= HEALTHY {
            self.next = FIRST;
        }
        let wait = self.next;
        self.next = wait.saturating_mul(2).min(LONGEST);
        wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_doubles_to_a_minute_and_a_minute_of_frames_resets_it() {
        let mut delay = RestartDelay::new();
        let mut after = |millis| delay.after(Duration::from_millis(millis)).as_secs();
        let failing: Vec<u64> = (0..8).map(|_| after(0)).collect();
        assert_eq!(failing, [1, 2, 4, 8, 16, 32, 60, 60]);
        assert_eq!(after(59_999), 60);
        assert_eq!(after(60_000), 1);
        assert_eq!(after(0), 2);
    }
}
