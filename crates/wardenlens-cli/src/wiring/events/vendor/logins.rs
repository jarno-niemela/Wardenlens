//! What the log says of the logins of a source, over all its drivers ([`LoginLog`]).

use wardenlens_core::camera::CameraId;

use super::Seen;
use super::hosts::Outcome;

/// The current driver's counts when they were last looked at, so that each change is logged once.
#[derive(Debug, Default)]
pub(super) struct LoginLog {
    downgraded: u64,
    unconfirmed: u32,
    /// Unconfirmed logins after which the next one waited, of all drivers.
    waits: u64,
}

impl LoginLog {
    /// A denied driver was replaced: the new one counts from zero.
    pub(super) fn driver_replaced(&mut self) {
        *self = Self {
            waits: self.waits,
            ..Self::default()
        };
    }

    /// What the driver's count of unconfirmed logins says of the attempt that did not connect.
    pub(super) fn outcome(&mut self, seen: Seen) -> Outcome {
        let before = std::mem::replace(&mut self.unconfirmed, seen.unconfirmed);
        // Only an accepted login lowers it.
        if seen.unconfirmed < before {
            return Outcome::LoggedIn;
        }
        Outcome::Unconfirmed(seen.unconfirmed.saturating_sub(before))
    }

    pub(super) fn downgraded(&mut self, camera: &CameraId, count: u64) {
        if count > self.downgraded {
            tracing::debug!(camera = %camera, downgraded_logins = count, "the camera chose a login encryption below AES");
        }
        self.downgraded = count;
    }

    /// One warning per attempt whose login got no answer. `count` is that of the host.
    pub(super) fn unconfirmed(&mut self, camera: &CameraId, count: u32, waits: bool) {
        if waits {
            self.waits = self.waits.saturating_add(1);
            tracing::warn!(camera = %camera, unconfirmed_logins = count, slowed_logins = self.waits, "the camera did not answer the login of its event source again; the next login waits 15 minutes, so that the account is not locked");
        } else {
            tracing::warn!(camera = %camera, unconfirmed_logins = count, "the camera did not answer the login of its event source");
        }
    }
}
