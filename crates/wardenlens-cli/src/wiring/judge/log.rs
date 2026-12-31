//! The line of each judgement, and its limit.

use std::time::Duration;

use tokio::time::Instant;
use wardenlens_core::camera::CameraId;
use wardenlens_core::motion::Judgement;

/// So many lines of one camera at `info` in each [`PERIOD`]. A camera that reports motion all day has up to 360 events
/// an hour.
pub(super) const MOST_LINES: u32 = 30;
pub(super) const PERIOD: Duration = Duration::from_mins(30);

/// Writes one line per judgement. Those above the limit go to `debug`, and the next one at `info` tells how many they were.
#[derive(Debug, Default)]
pub(super) struct Lines {
    since: Option<Instant>,
    written: u32,
    held_back: u32,
}

impl Lines {
    /// `mask` is how the mask is used and `analysis` the state of the analysis, both at this moment.
    pub(super) fn judged(
        &mut self,
        camera: &CameraId,
        judgement: Judgement,
        (mask, analysis): (&str, &str),
    ) {
        let (event, verdict) = (judgement.event.get(), judgement.verdict().as_str());
        let (reason, complete) = (judgement.finding.as_str(), judgement.is_complete);
        if let Some(held_back) = self.admit(Instant::now()) {
            tracing::info!(camera = %camera, event, verdict, reason, complete, mask, analysis, held_back, "motion event judged");
        } else {
            tracing::debug!(camera = %camera, event, verdict, reason, complete, mask, analysis, "motion event judged");
        }
    }

    /// `Some(held_back)` when a line at `now` is written at `info`.
    fn admit(&mut self, now: Instant) -> Option<u32> {
        let is_over = |since| now.saturating_duration_since(since) >= PERIOD;
        if self.since.is_none_or(is_over) {
            self.since = Some(now);
            self.written = 0;
        }
        if self.written >= MOST_LINES {
            self.held_back = self.held_back.saturating_add(1);
            return None;
        }
        self.written = self.written.saturating_add(1);
        Some(std::mem::take(&mut self.held_back))
    }
}
