//! `POST /api/v1/session`: the login (ADR 0009 sections 2.4, 2.5, 3.5, 4.4, 5).
//!
//! The order of a request: head checks that cost the server nothing (`Origin`, transport,
//! `Content-Type`, `Content-Length`), a peer address (none: `503`, fail closed), admission (8
//! slots and one login per peer key, an armed `LoginAdmission`), the peer peek, the body read under its own deadline and
//! limit, the throttle reservation, then **one spawned task that owns the outcome**: it takes the
//! hash units, verifies on the blocking pool, rehashes best effort, inserts the session
//! conditionally and records the result in the throttle, whatever the client does. The request
//! future only waits for it (10 s at most).

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use super::SessionUsers;
use axum::body::to_bytes;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::header::CONTENT_LENGTH;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use secrecy::SecretString;
use serde::Deserialize;
use utoipa::ToSchema;
use wardenlens_core::auth_store::SessionStore;
use wardenlens_core::throttle::{NameKey, Peer, Refused, Scope};
use wardenlens_core::user::{UserRecord, Username};

use super::admission::Held;
use super::job::{self, Job, Outcome, Resolution};
use super::{
    BODY_DEADLINE, Bootstrap, MAX_LOGIN_BODY, Refusal, STORE_STEP, SessionService,
    bootstrap_response, is_json, read_failure, too_many, unavailable,
};
use crate::error::{ErrorBody, coded_response, error_response};
use crate::session_codec::{digest, read_session_cookie};

/// The login request body. `deny_unknown_fields`: no other key is ever interpreted, and a missing
/// one is a `400`. It has no `Debug`; the password is wrapped the moment it is parsed.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "the fields are documented in the OpenAPI schema only"
)]
pub(crate) struct LoginRequest {
    /// The login name; lowercased by the server.
    username: String,
    /// The password, 1 to 256 bytes are checked; never logged.
    password: String,
}

fn peer_ip(req: &Request) -> Option<IpAddr> {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip())
}

/// The declared length: required, a decimal number, one header.
fn declared_length(headers: &HeaderMap) -> Result<usize, Refusal> {
    let bad = || Box::new(error_response(StatusCode::BAD_REQUEST));
    let mut it = headers.get_all(CONTENT_LENGTH).iter();
    let (Some(v), None) = (it.next(), it.next()) else {
        return Err(bad());
    };
    let text = v.to_str().map_err(|_| bad())?;
    if text.is_empty() || text.len() > 10 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    text.parse::<usize>().map_err(|_| bad())
}

impl<U, S> SessionService<U, S>
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    /// The checks made from the request head alone (ADR 0009 section 5.1): a refusal holds
    /// nothing and charges nothing.
    fn check_head(&self, headers: &HeaderMap, peer: Option<IpAddr>) -> Result<(), Refusal> {
        if !self.origin_allowed(headers) {
            return Err(Box::new(coded_response(
                StatusCode::FORBIDDEN,
                "origin_not_allowed",
            )));
        }
        // A missing peer address is treated as non-loopback: fail closed.
        let loopback = peer.is_some_and(|ip| ip.to_canonical().is_loopback());
        if !self.cfg.tls && !loopback {
            return Err(Box::new(coded_response(
                StatusCode::FORBIDDEN,
                "insecure_transport",
            )));
        }
        if !is_json(headers) {
            return Err(Box::new(coded_response(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_media_type",
            )));
        }
        if declared_length(headers)? > MAX_LOGIN_BODY {
            return Err(Box::new(error_response(StatusCode::PAYLOAD_TOO_LARGE)));
        }
        Ok(())
    }

    fn refused(&self, r: Refused, peer: IpAddr, name_digest: Option<&str>) -> Response {
        if self.sample_refusal() {
            tracing::warn!(
                %peer, name_digest = name_digest.unwrap_or("-"), scope = ?r.scope,
                retry_after = r.retry_after_secs, "login refused by the throttle (sampled)"
            );
        }
        if r.scope == Scope::Capacity {
            return unavailable();
        }
        too_many(r.retry_after_secs)
    }

    /// The user named by a submitted name, from the store (the stand-in for #293's snapshot).
    async fn find_user(&self, lowered: &str) -> Result<Option<UserRecord>, ()> {
        let Ok(name) = Username::parse(lowered) else {
            return Ok(None);
        };
        // A store step like the others: bounded by `STORE_STEP`, so a read that never answers is a
        // server-side `503` (uncharged, everything released), not a slot held until the 30 s
        // `TimeoutLayer` drops the future with its admission still armed.
        let listed = tokio::time::timeout(STORE_STEP, self.users.list())
            .await
            .map_err(|_| tracing::error!("login user read timed out"))?;
        let all = listed.map_err(|e| {
            tracing::error!(cause = %e, "login could not read the users");
        })?;
        Ok(all.into_iter().find(|u| u.name.as_str() == name.as_str()))
    }
}

/// Reads the body under the 2 s deadline and the 4 KiB limit. The caller's armed
/// [`LoginAdmission`](super::admission::LoginAdmission) charges every end without a
/// verification (section 5.1), so a failure here records nothing itself.
async fn read_body(req: Request) -> Result<axum::body::Bytes, Refusal> {
    let read = tokio::time::timeout(BODY_DEADLINE, to_bytes(req.into_body(), MAX_LOGIN_BODY));
    let failure = match read.await {
        Ok(Ok(bytes)) => return Ok(bytes),
        Ok(Err(e)) => read_failure(&e),
        Err(_) => StatusCode::REQUEST_TIMEOUT,
    };
    Err(Box::new(error_response(failure)))
}

/// The parsed body, or the `400`.
fn parse_body(bytes: &[u8]) -> Option<(String, SecretString)> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Raw {
        username: String,
        password: String,
    }
    // serde would also accept a positional array for a struct; only an object is a login.
    if bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return None;
    }
    let raw: Raw = serde_json::from_slice(bytes).ok()?;
    Some((raw.username, SecretString::from(raw.password)))
}

/// Logs in with a username and password and starts a session.
#[utoipa::path(
    post,
    path = "/api/v1/session",
    request_body(content = LoginRequest, content_type = "application/json"),
    responses(
        (status = 200, description = "Logged in; `Set-Cookie` carries the session", body = super::Bootstrap),
        (status = 400, description = "Malformed body, unknown or missing key, or a missing or non-numeric `Content-Length`", body = ErrorBody),
        (status = 401, description = "Wrong credentials (the same body for every cause)", body = ErrorBody),
        (status = 403, description = "`origin_not_allowed` or `insecure_transport`", body = ErrorBody),
        (status = 408, description = "The body was not complete within 2 s of the head", body = ErrorBody),
        (status = 413, description = "Body over 4 KiB", body = ErrorBody),
        (status = 415, description = "Not `application/json`", body = ErrorBody),
        (status = 429, description = "Throttled; `Retry-After`", body = ErrorBody),
        (status = 503, description = "Unavailable; `Retry-After: 5`", body = ErrorBody)
    ),
    security(())
)]
pub(crate) async fn login<U, S>(
    State(svc): State<Arc<SessionService<U, S>>>,
    req: Request,
) -> Response
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    let ip = peer_ip(&req);
    if let Err(resp) = svc.check_head(req.headers(), ip) {
        return *resp;
    }
    // No peer address (the listener was not served with connect info): there is no key to
    // admit, throttle or charge, and sharing one would let a client spend everybody's budget. The
    // login fails closed, holding nothing (ADR 0009 section 5.1).
    let Some(peer_addr) = ip else {
        if svc.sample_refusal() {
            tracing::warn!("login refused: the request carries no peer address");
        }
        return unavailable();
    };
    // The login ignores every credential, but a single valid session cookie is revoked inside
    // the insert transaction (section 3.5).
    let revoke = read_session_cookie(req.headers(), svc.cookie).map(|id| digest(&id));
    let peer = Peer::new(peer_addr);
    // Eight slots and one login per peer key, both before the body is read. Armed: every end
    // that is not disarmed below charges the peer (the unverified-login charge, section 5.1).
    let Ok(mut admission) = svc.admit(peer.key()) else {
        return unavailable();
    };
    // The admission peek: a peer key already at its hard limit is refused before the body, with
    // the guard disarmed (that refusal costs the server no slot time).
    let peeked = svc.throttle().peek_peer(svc.now(), peer.key());
    if let Err(r) = peeked {
        admission.disarm();
        return svc.refused(r, peer_addr, None);
    }
    let bytes = match read_body(req).await {
        Ok(b) => b,
        Err(resp) => return *resp,
    };
    let Some((username, password)) = parse_body(&bytes) else {
        return error_response(StatusCode::BAD_REQUEST);
    };
    let lowered = username.to_ascii_lowercase();
    let name_key = NameKey::from_submitted(&lowered);
    let name_digest = svc.name_digest(name_key.as_str());
    // Reserve before the user scan, so a flood cannot make every attempt pay for the store first.
    let reserved = svc.throttle().try_reserve(svc.now(), &name_key, &peer);
    let reservation = match reserved {
        Ok(r) => Held::new(Arc::clone(&svc), r),
        Err(r) => {
            // A capacity refusal is the server's own limit: uncharged. Any other scope charges.
            if r.scope == Scope::Capacity {
                admission.disarm();
            }
            return svc.refused(r, peer_addr, Some(&name_digest));
        }
    };
    let Ok(user) = svc.find_user(&lowered).await else {
        // The store failed, not the client: released, never a counted failure, never charged.
        admission.disarm();
        reservation.resolve(Resolution::Release);
        return unavailable();
    };
    let job = Job {
        reservation,
        admission,
        user,
        password,
        revoke,
        name_digest,
        peer: peer_addr,
    };
    respond(&svc, job::run(&svc, job).await)
}

fn respond<U, S>(svc: &SessionService<U, S>, outcome: Outcome) -> Response {
    match outcome {
        Outcome::Granted(g) => {
            let cookie = svc.session_cookie(&g.id, &g.record, g.record.created_at);
            let body: Bootstrap = svc.bootstrap(&g.user, &g.id, &g.record);
            bootstrap_response(body, Some(cookie))
        }
        Outcome::Unauthorized => super::unauthorized(None),
        Outcome::Unavailable => unavailable(),
    }
}
