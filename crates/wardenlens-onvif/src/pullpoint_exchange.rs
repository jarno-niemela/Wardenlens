//! The requests of the subscription loop: one attempt each, to the configured host only (task
//! #314). Split from [`crate::pullpoint_source`] for size.

use std::time::Duration;

use wardenlens_core::connection::FailureKind;
use wardenlens_core::time::{DurationMs, MonoMs};

use crate::OnvifClient;
use crate::OnvifError;
use crate::pullpoint::{
    ACTION_CREATE, PullPointAddress, PullPointRequest, create_pull_point_request,
    parse_create_pull_point_response,
};
use crate::pullpoint_lifetime::{CameraTimes, camera_times};
use crate::transport::{ClientConfig, Request1, post_with_attempts};

/// The interval after which a subscription is renewed when the camera named no usable lifetime:
/// half of the 60 s asked for (`SUBSCRIPTION_TERMINATION`). It is also the **longest** interval
/// ever used, whatever the camera grants, so a camera that overstates its lifetime is still
/// renewed every 30 s.
pub const RENEW_AFTER: DurationMs = DurationMs::from_secs(30);
/// The shortest gap between two renewals, and between the creation and the first renewal: a tiny
/// or hostile grant cannot make a request storm. Guaranteed: at most one renewal is sent per
/// `MIN_RENEW_AFTER` of monotonic time, and at least one pull is sent between two renewals.
pub const MIN_RENEW_AFTER: DurationMs = DurationMs::from_secs(1);

/// The least time a pull is given, and the least left before a renewal that a pull is still sent
/// for: with less, the renewal goes first.
pub const MIN_PULL: DurationMs = DurationMs::from_secs(1);

/// A live subscription.
pub(crate) struct Live {
    pub(crate) port: u16,
    pub(crate) target: String,
    pub(crate) renew_due: MonoMs,
    /// The camera's clock minus our monotonic clock in milliseconds, from the last reply that had
    /// a `CurrentTime` (taken at the moment the request was sent).
    offset: Option<i64>,
    /// The last lifetime a reply granted.
    last_grant: Option<DurationMs>,
    /// When the last renewal (or, at first, the creation) was sent.
    last_renew_sent: MonoMs,
    /// A pull has been sent since the last renewal (true until the first renewal).
    pulled_since_renew: bool,
}

impl Live {
    /// Takes the times of a creation or renew reply to a request sent at `started`: the next
    /// renewal is half the granted lifetime on. A reply without `CurrentTime` is read against the
    /// camera clock worked out from the last one that had it; a reply that yields no usable grant
    /// keeps the last grant, so a short grant is never stretched to the 30 s fallback.
    pub(crate) fn take_reply(&mut self, started: MonoMs, times: CameraTimes) {
        let started_ms = i64::try_from(started.as_millis()).unwrap_or(i64::MAX);
        let estimate = self.offset.and_then(|o| o.checked_add(started_ms));
        if let Some(current) = times.current {
            self.offset = current.checked_sub(started_ms);
        }
        let grant = times.grant(estimate).or(self.last_grant);
        self.last_grant = grant;
        self.renew_due = started.saturating_add(renew_interval(grant));
    }

    /// The longest `PullMessages` timeout, in whole seconds, that ends before the renewal is due
    /// (at least 1, at most `full`).
    pub(crate) fn pull_secs(&self, now: MonoMs, full: u64) -> u64 {
        let left = self.renew_due.saturating_duration_since(now).as_millis();
        left.checked_div(1000).unwrap_or(0).clamp(1, full)
    }

    /// True when the renewal goes before the next pull: less than [`MIN_PULL`] is left before it
    /// is due, at least [`MIN_RENEW_AFTER`] has passed since the last one was sent, and a pull
    /// has been sent since. Otherwise a pull is sent (clipped to [`Self::pull_secs`]). `renew_due` is never under [`MIN_RENEW_AFTER`] after the
    /// last renewal was sent, so a pull is never clipped below the gap.
    pub(crate) fn renew_first(&self, now: MonoMs) -> bool {
        self.pulled_since_renew
            && now >= self.last_renew_sent.saturating_add(MIN_RENEW_AFTER)
            && now.saturating_add(MIN_PULL) > self.renew_due
    }

    /// Records that a renewal was sent at `started`.
    pub(crate) fn renew_sent(&mut self, started: MonoMs) {
        self.last_renew_sent = started;
        self.pulled_since_renew = false;
    }

    /// Records that a pull was sent.
    pub(crate) fn pull_sent(&mut self) {
        self.pulled_since_renew = true;
    }
}

/// The renewal interval for a grant: half of it, within [`MIN_RENEW_AFTER`] and [`RENEW_AFTER`];
/// [`RENEW_AFTER`] when the camera named none.
pub(crate) fn renew_interval(granted: Option<DurationMs>) -> DurationMs {
    granted.map_or(RENEW_AFTER, |g| {
        let half = DurationMs::from_millis(g.as_millis().checked_div(2).unwrap_or(0));
        half.max(MIN_RENEW_AFTER).min(RENEW_AFTER)
    })
}

/// One request to the configured host: a single attempt, because the source's loop owns the
/// retry. `head_deadline` shortens, never lengthens, how long the camera may take to answer.
/// `build` runs once per attempt, so every attempt has a fresh nonce and `Created`
/// (the `Request1::body` contract).
pub(crate) async fn exchange<T>(
    client: &OnvifClient,
    port: u16,
    path: &str,
    action: &'static str,
    head_deadline: Option<Duration>,
    build: impl Fn() -> Result<PullPointRequest, OnvifError> + Sync,
    parse: impl FnOnce(&[u8]) -> Result<T, OnvifError>,
) -> Result<T, OnvifError> {
    let body = || build().map(|r| r.envelope);
    let req = Request1 {
        host: client.host(),
        port,
        path,
        action,
        body: &body,
    };
    let mut cfg: ClientConfig = *client.config();
    if let Some(d) = head_deadline {
        cfg.request_timeout = cfg.request_timeout.min(d);
    }
    let (status, reply) = post_with_attempts(&req, &cfg, 1).await?;
    match parse(&reply) {
        Ok(v) if (200..300).contains(&status) => Ok(v),
        Err(e @ (OnvifError::SoapFault | OnvifError::NotAuthorized)) => Err(e),
        Err(e) if (200..300).contains(&status) => Err(e),
        _ => Err(OnvifError::HttpStatus { status }),
    }
}

/// `CreatePullPointSubscription`: the checked address and the lifetime the camera granted.
pub(crate) async fn create(client: &OnvifClient, now: MonoMs) -> Result<Live, OnvifError> {
    let (address, times): (PullPointAddress, CameraTimes) = exchange(
        client,
        client.port().get(),
        client.events_path(),
        ACTION_CREATE,
        None,
        || create_pull_point_request(client.credential(), None),
        |r| {
            let address = parse_create_pull_point_response(r, client.host())?;
            Ok((
                address,
                camera_times(r, "CreatePullPointSubscriptionResponse"),
            ))
        },
    )
    .await?;
    let mut live = Live {
        port: address.port().get(),
        target: address.request_target(),
        renew_due: now,
        offset: None,
        last_grant: None,
        last_renew_sent: now,
        pulled_since_renew: true,
    };
    live.take_reply(now, times);
    Ok(live)
}

/// What kind of failure `e` is, for core's connection state. Every variant is listed: a new
/// `OnvifError` must be classified on purpose.
pub(crate) fn classify(e: &OnvifError) -> FailureKind {
    match e {
        OnvifError::Unauthorized | OnvifError::NotAuthorized => FailureKind::Auth,
        OnvifError::Timeout => FailureKind::Timeout,
        OnvifError::Unreachable { .. } | OnvifError::Transport => FailureKind::Refused,
        // The request could not be built: nothing was sent, and retrying will not change that.
        OnvifError::UserNotXmlSafe
        | OnvifError::Random
        | OnvifError::Clock
        | OnvifError::InvalidServicePath
        | OnvifError::InvalidToken => FailureKind::Other,
        // The camera answered, and the answer is not what the call needs.
        OnvifError::EmptyReply
        | OnvifError::BodyTooLarge
        | OnvifError::NotUtf8
        | OnvifError::UnsupportedEncoding
        | OnvifError::DocType
        | OnvifError::Malformed { .. }
        | OnvifError::TooDeep
        | OnvifError::TooManyElements
        | OnvifError::TooManyNamespaces
        | OnvifError::SoapFault
        | OnvifError::MissingElement { .. }
        | OnvifError::InvalidField { .. }
        | OnvifError::TooManyProfiles
        | OnvifError::StreamUriScheme
        | OnvifError::StreamUriAuthority
        | OnvifError::StreamUriPort
        | OnvifError::StreamUriPath(_)
        | OnvifError::SubscriptionAddress(_)
        | OnvifError::HttpStatus { .. } => FailureKind::Protocol,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live(due: u64) -> Live {
        Live {
            port: 1,
            target: String::new(),
            renew_due: MonoMs::from_millis(due),
            offset: None,
            last_grant: None,
            last_renew_sent: MonoMs::from_millis(0),
            pulled_since_renew: true,
        }
    }

    #[test]
    fn a_pull_gets_whole_seconds_between_one_and_the_full_timeout() {
        let at = |now| live(10_000).pull_secs(MonoMs::from_millis(now), 5);
        assert_eq!(at(0), 5);
        assert_eq!(at(5_000), 5);
        assert_eq!(at(5_001), 4);
        assert_eq!(at(8_999), 1);
        assert_eq!(at(9_000), 1);
        // Less than a second left, or already past: the floor of 1 (the caller renews instead).
        assert_eq!(at(9_001), 1);
        assert_eq!(at(20_000), 1);
    }
}
