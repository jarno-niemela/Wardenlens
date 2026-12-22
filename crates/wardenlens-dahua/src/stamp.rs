//! The two injected clocks. The wall clock only stamps; every deadline is monotonic.

use std::time::Duration;

use wardenlens_core::events::Arrival;
use wardenlens_core::time::{Clock, DurationMs, MonoMs, MonotonicClock, UnixMs, WallClockError};

pub(crate) fn duration(d: DurationMs) -> Duration {
    Duration::from_millis(d.as_millis())
}

pub(crate) struct Clocks<W, M> {
    pub(crate) wall: W,
    pub(crate) mono: M,
}

/// When a read finished; `wall` is `None` outside 2000 to 2099.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Stamp {
    pub(crate) wall: Option<UnixMs>,
    pub(crate) mono: MonoMs,
}

impl<W: Clock, M: MonotonicClock> Clocks<W, M> {
    pub(crate) fn now(&self) -> MonoMs {
        self.mono.now()
    }

    pub(crate) fn stamp(&self) -> Stamp {
        Stamp {
            wall: UnixMs::try_from(self.wall.now()).ok(),
            mono: self.mono.now(),
        }
    }

    /// The wall time clamped into 2000 to 2099, for `Connected` and `Lost`: a state change is
    /// never lost to a wrong clock.
    pub(crate) fn clamped(&self) -> Arrival {
        let wall = match UnixMs::try_from(self.wall.now()) {
            Ok(w) => w,
            Err(WallClockError::TooLate(_)) => UnixMs::MAX,
            Err(_) => UnixMs::MIN,
        };
        Arrival {
            wall,
            mono: self.mono.now(),
        }
    }
}
