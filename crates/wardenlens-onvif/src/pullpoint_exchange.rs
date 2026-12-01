//! The requests of the subscription loop: one attempt each, to the configured host only (task
//! #314). Split from [`crate::pullpoint_source`] for size.

use wardenlens_core::connection::FailureKind;
use wardenlens_core::time::{DurationMs, MonoMs};

use crate::OnvifClient;
use crate::OnvifError;
use crate::pullpoint::{
    ACTION_CREATE, PullPointAddress, PullPointRequest, create_pull_point_request,
    parse_create_pull_point_response,
};
use crate::pullpoint_lifetime::granted_lifetime;
use crate::transport::{Request1, post_with_attempts};

/// The interval after which a subscription is renewed when the camera named no usable lifetime:
/// half of the 60 s asked for (`SUBSCRIPTION_TERMINATION`). It is also the **longest** interval
/// ever used, whatever the camera grants, so a camera that overstates its lifetime is still
/// renewed every 30 s.
pub const RENEW_AFTER: DurationMs = DurationMs::from_secs(30);
/// The shortest interval between renewals: a tiny or hostile grant cannot make a request storm.
pub const MIN_RENEW_AFTER: DurationMs = DurationMs::from_secs(1);

/// A live subscription.
pub(crate) struct Live {
    pub(crate) port: u16,
    pub(crate) target: String,
    pub(crate) renew_due: MonoMs,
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
/// retry. `build` runs once per attempt, so every attempt has a fresh nonce and `Created`
/// (the `Request1::body` contract).
pub(crate) async fn exchange<T>(
    client: &OnvifClient,
    port: u16,
    path: &str,
    action: &'static str,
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
    let (status, reply) = post_with_attempts(&req, client.config(), 1).await?;
    match parse(&reply) {
        Ok(v) if (200..300).contains(&status) => Ok(v),
        Err(e @ (OnvifError::SoapFault | OnvifError::NotAuthorized)) => Err(e),
        Err(e) if (200..300).contains(&status) => Err(e),
        _ => Err(OnvifError::HttpStatus { status }),
    }
}

/// `CreatePullPointSubscription`: the checked address and the lifetime the camera granted.
pub(crate) async fn create(client: &OnvifClient, now: MonoMs) -> Result<Live, OnvifError> {
    let (address, granted): (PullPointAddress, Option<DurationMs>) = exchange(
        client,
        client.port().get(),
        client.events_path(),
        ACTION_CREATE,
        || create_pull_point_request(client.credential(), None),
        |r| {
            let address = parse_create_pull_point_response(r, client.host())?;
            Ok((
                address,
                granted_lifetime(r, "CreatePullPointSubscriptionResponse"),
            ))
        },
    )
    .await?;
    Ok(Live {
        port: address.port().get(),
        target: address.request_target(),
        renew_due: now.saturating_add(renew_interval(granted)),
    })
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
