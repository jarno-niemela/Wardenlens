//! The lifetime a camera granted a subscription (task #314 round 2). ONVIF lets the device choose
//! the termination time: the creation reply and the renew reply carry `CurrentTime` and
//! `TerminationTime`, both on the **camera's** clock. Only their difference is used, so neither
//! the camera's clock offset nor our wall clock enters (ADR 0002: camera clocks are untrusted).
//!
//! `epoch_ms` counts days with floor division, so year 0 (a camera whose clock was never set) is
//! exact too.
//!
//! The difference is accepted when it is more than 0 and at most [`MAX_GRANT_MS`]; a missing or
//! malformed time, a calendar-invalid one, a non-positive or absurd difference is `None`, and the
//! caller falls back to the lifetime it asked for (`PT60S`).

use wardenlens_core::time::DurationMs;

use crate::soap::Doc;

/// Longest grant that is believed: 24 hours.
pub(crate) const MAX_GRANT_MS: u64 = 24 * 60 * 60 * 1000;

/// The two times of a `CreatePullPointSubscriptionResponse` or `RenewResponse`, in milliseconds
/// since the epoch on the camera's clock. Either may be missing: `CurrentTime` is optional in
/// WS-BaseNotification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CameraTimes {
    pub current: Option<i64>,
    pub termination: Option<i64>,
}

/// Reads the times of `response` in `reply`; a missing or malformed one is `None`.
pub(crate) fn camera_times(reply: &[u8], response: &'static str) -> CameraTimes {
    let none = CameraTimes {
        current: None,
        termination: None,
    };
    let Ok(doc) = Doc::parse(reply) else {
        return none;
    };
    let Ok(r) = doc.response(response) else {
        return none;
    };
    let read = |name: &str| {
        let e = doc.elem(doc.child(r, name)?)?;
        if e.text_too_long {
            return None;
        }
        epoch_ms(e.text.trim())
    };
    CameraTimes {
        current: read("CurrentTime"),
        termination: read("TerminationTime"),
    }
}

impl CameraTimes {
    /// `Termination - base` where `base` is the camera's `CurrentTime`, or else `estimate` (the
    /// camera's clock now, worked out by the caller from an earlier reply that had both). `None`
    /// unless that is more than 0 and at most [`MAX_GRANT_MS`].
    pub(crate) fn grant(&self, estimate: Option<i64>) -> Option<DurationMs> {
        let base = self.current.or(estimate)?;
        let diff = u64::try_from(self.termination?.checked_sub(base)?).ok()?;
        (diff > 0 && diff <= MAX_GRANT_MS).then(|| DurationMs::from_millis(diff))
    }
}

#[cfg(test)]
/// `Termination - Current` of the child elements of `response` in `reply`, or `None`.
pub(crate) fn granted_lifetime(reply: &[u8], response: &'static str) -> Option<DurationMs> {
    camera_times(reply, response).grant(None)
}

fn number(b: &[u8], from: usize, len: usize) -> Option<i64> {
    let digits = b.get(from..from.checked_add(len)?)?;
    if !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(digits).ok()?.parse().ok()
}

const fn is_leap(y: i64) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}

/// Milliseconds since the epoch of `YYYY-MM-DDThh:mm:ss[.f{1,9}]Z`, or `None` for another shape
/// or a date that does not exist (month 13, 30 February, second 60).
#[expect(
    clippy::arithmetic_side_effects,
    clippy::integer_division,
    reason = "Hinnant's days-from-civil on i64; every input is a validated 4-digit year or a bounded field"
)]
pub(crate) fn epoch_ms(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    let (year, month, day) = (
        number(bytes, 0, 4)?,
        number(bytes, 5, 2)?,
        number(bytes, 8, 2)?,
    );
    let (hour, minute, second) = (
        number(bytes, 11, 2)?,
        number(bytes, 14, 2)?,
        number(bytes, 17, 2)?,
    );
    let shape = [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':')];
    if !shape.iter().all(|(i, c)| bytes.get(*i) == Some(c)) {
        return None;
    }
    let ms = match bytes.get(19..)? {
        [b'Z'] => 0,
        [b'.', frac @ .., b'Z'] if (1..=9).contains(&frac.len()) => {
            let mut v = 0_i64;
            for i in 0..3 {
                let digit = frac.get(i).copied().unwrap_or(b'0');
                if !digit.is_ascii_digit() {
                    return None;
                }
                v = v * 10 + i64::from(digit - b'0');
            }
            if !frac.iter().all(u8::is_ascii_digit) {
                return None;
            }
            v
        }
        _ => return None,
    };
    let month_days = [
        31,
        if is_leap(year) { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let in_month = *month_days.get(usize::try_from(month.checked_sub(1)?).ok()?)?;
    if !(1..=in_month).contains(&day) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let shifted = if month <= 2 { year - 1 } else { year };
    let era = shifted.div_euclid(400);
    let yoe = shifted - era * 400;
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 24 + hour) * 60 + minute) * 60_000 + second * 1000 + ms)
}
