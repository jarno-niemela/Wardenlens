//! The logins of a source over all its drivers: what the log says of them, and the limit that a
//! new driver would forget.
//!
//! A driver spaces its logins once some in a row got no answer, because each may be a wrong
//! password that locks the account. It counts from zero, so a driver that replaces a denied one
//! would be quick again: denials between unclear logins would switch the limit off. [`Logins`]
//! therefore adds what the drivers before it had counted, and says when the source has to wait.

use wardenlens_core::camera::CameraId;

use super::Seen;

#[derive(Debug, Default)]
pub(super) struct Logins {
    /// Unconfirmed logins in a row that replaced drivers had counted.
    carried: u32,
    /// The current driver's counts when they were last looked at.
    downgraded: u64,
    unconfirmed: u32,
    /// Unconfirmed logins after which the next one waited, of all drivers.
    waits: u64,
}

impl Logins {
    /// A denied driver was replaced: the new one counts from zero.
    pub(super) fn driver_replaced(&mut self) {
        *self = Self {
            carried: self.carried.saturating_add(self.unconfirmed),
            waits: self.waits,
            ..Self::default()
        };
    }

    /// The source connected. A driver whose own count is zero then had its login accepted (or the
    /// camera asked for none), which settles the earlier ones.
    pub(super) fn connected(&mut self, seen: Seen) {
        if seen.unconfirmed == 0 {
            self.carried = 0;
        }
    }

    pub(super) fn downgraded(&mut self, camera: &CameraId, count: u64) {
        if count > self.downgraded {
            tracing::debug!(camera = %camera, downgraded_logins = count, "the camera chose a login encryption below AES");
        }
        self.downgraded = count;
    }

    /// One warning per login without an answer. `true` when the next login has to wait: from the
    /// `quick`th in a row on. That holds for the driver's own count too, which makes the driver
    /// wait anyway, for the same time.
    pub(super) fn unconfirmed(&mut self, camera: &CameraId, seen: Seen, quick: u32) -> bool {
        let new = seen.unconfirmed > self.unconfirmed;
        self.unconfirmed = seen.unconfirmed;
        if !new {
            return false;
        }
        let count = self.carried.saturating_add(seen.unconfirmed);
        let waits = count >= quick;
        if waits {
            self.waits = self.waits.saturating_add(1);
            tracing::warn!(camera = %camera, unconfirmed_logins = count, slowed_logins = self.waits, "the camera did not answer the login of its event source again; the next login waits 15 minutes, so that the account is not locked");
        } else {
            tracing::warn!(camera = %camera, unconfirmed_logins = count, "the camera did not answer the login of its event source");
        }
        waits
    }
}
