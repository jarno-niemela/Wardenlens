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
use axum::http::header::{CONTENT_LENGTH, ORIGIN};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use secrecy::SecretString;
use serde::Deserialize;
use utoipa::ToSchema;
use wardenlens_core::auth_store::SessionStore;
use wardenlens_core::throttle::{NameKey, Peer, Refused, Scope};
use wardenlens_core::user::{UserRecord, Username};

use super::admission::{Held, LoginAdmission};
use super::job::{self, Granted, Job, Outcome, Purpose, Resolution};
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
    /// The login name; the server ignores spaces and line breaks around it and lowercases it.
    username: String,
    /// The password, 1 to 256 bytes are checked; never logged.
    password: String,
}

pub(super) fn peer_ip(req: &Request) -> Option<IpAddr> {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip())
}

/// Longest part of a refused `Origin` in a log line, characters.
const LOGGED_ORIGIN_CHARS: usize = 128;

/// Why a login was refused before its password was looked at. The names are in the log line.
#[derive(Debug, Clone, Copy)]
pub(super) enum Early {
    /// No `Origin`, several, or one that is not configured.
    Origin,
    /// Plain HTTP from another host.
    Transport,
    /// Not `application/json`.
    ContentType,
    /// `Content-Length` missing, repeated or not a number.
    Length,
    /// The declared or the real body is over the limit ([`MAX_LOGIN_BODY`] for a login).
    TooLarge,
    /// The body was not complete within [`BODY_DEADLINE`].
    BodyTimeout,
    /// The body could not be read to its end.
    BodyBroken,
    /// The body is not a JSON object with exactly a name and a password.
    BodyNotALogin,
}

impl Early {
    pub(super) fn response(self) -> Response {
        match self {
            Self::Origin => coded_response(StatusCode::FORBIDDEN, "origin_not_allowed"),
            Self::Transport => coded_response(StatusCode::FORBIDDEN, "insecure_transport"),
            Self::ContentType => {
                coded_response(StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported_media_type")
            }
            Self::Length | Self::BodyBroken | Self::BodyNotALogin => {
                error_response(StatusCode::BAD_REQUEST)
            }
            Self::TooLarge => error_response(StatusCode::PAYLOAD_TOO_LARGE),
            Self::BodyTimeout => error_response(StatusCode::REQUEST_TIMEOUT),
        }
    }
}

/// The `Origin` of a request as a log line shows it: quoted, escaped and cut, or a word without quotes. A value with a
/// user part is not shown: no browser sends one, and it could hold a name and a password.
fn logged_origin(headers: &HeaderMap) -> String {
    let mut it = headers.get_all(ORIGIN).iter();
    let Some(value) = it.next() else {
        return "absent".to_owned();
    };
    if it.next().is_some() {
        return "several".to_owned();
    }
    match value.to_str() {
        Ok(text) if !text.contains('@') => {
            let mut chars = text.chars();
            let shown: String = chars.by_ref().take(LOGGED_ORIGIN_CHARS).collect();
            let cut = if chars.next().is_some() { "..." } else { "" };
            format!("{shown:?}{cut}")
        }
        _ => "unreadable".to_owned(),
    }
}

/// The declared length: required, a decimal number, one header.
fn declared_length(headers: &HeaderMap) -> Result<usize, Early> {
    let mut it = headers.get_all(CONTENT_LENGTH).iter();
    let (Some(v), None) = (it.next(), it.next()) else {
        return Err(Early::Length);
    };
    let text = v.to_str().map_err(|_| Early::Length)?;
    if text.is_empty() || text.len() > 10 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Early::Length);
    }
    text.parse::<usize>().map_err(|_| Early::Length)
}

/// A password check that was let in ([`SessionService::enter`]).
pub(super) struct Entered<U, S> {
    pub(super) admission: LoginAdmission<U, S>,
    peer: Peer,
    pub(super) ip: IpAddr,
}

impl<U, S> SessionService<U, S>
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    /// The checks made from the request head alone (ADR 0009 section 5.1): a refusal holds
    /// nothing and charges nothing.
    pub(super) fn check_head(
        &self,
        headers: &HeaderMap,
        peer: Option<IpAddr>,
        max_body: usize,
    ) -> Result<(), Early> {
        if !self.origin_allowed(headers) {
            return Err(Early::Origin);
        }
        // A missing peer address is treated as non-loopback: fail closed.
        let loopback = peer.is_some_and(|ip| ip.to_canonical().is_loopback());
        if !self.cfg.tls && !loopback {
            return Err(Early::Transport);
        }
        if !is_json(headers) {
            return Err(Early::ContentType);
        }
        if declared_length(headers)? > max_body {
            return Err(Early::TooLarge);
        }
        Ok(())
    }

    /// Answers a refusal before the password check and logs it, sampled; a refused origin has its own count (#919).
    fn refuse_early(&self, reason: Early, peer: Option<IpAddr>, origin: &str) -> Response {
        let sampled = match reason {
            Early::Origin => self.sample_refused_origin(),
            _ => self.sample_early_refusal(),
        };
        if sampled {
            tracing::warn!(
                peer = peer.map(tracing::field::display), ?reason, %origin,
                "login refused before the password check (sampled)"
            );
        }
        reason.response()
    }

    /// Lets a password check in, before its body is read (ADR 0009 section 5.1): eight slots and one
    /// check per peer key. The admission is armed: every end that does not disarm it charges the
    /// peer. A peer key already at its hard limit is refused with the guard disarmed (that refusal
    /// costs the server no slot time).
    ///
    /// Without a peer address (the listener was not served with connect info) there is no key to
    /// admit, throttle or charge, and sharing one would let a client spend everybody's budget: it
    /// fails closed, holding nothing.
    pub(super) fn enter(self: &Arc<Self>, ip: Option<IpAddr>) -> Result<Entered<U, S>, Refusal> {
        let Some(ip) = ip else {
            if self.sample_refusal() {
                tracing::warn!("login refused: the request carries no peer address");
            }
            return Err(Box::new(unavailable()));
        };
        let peer = Peer::new(ip);
        let mut admission = self
            .admit(peer.key())
            .map_err(|_| Box::new(unavailable()))?;
        let peeked = self.throttle().peek_peer(self.now(), peer.key());
        if let Err(r) = peeked {
            admission.disarm();
            return Err(Box::new(self.refused(r, ip, None)));
        }
        Ok(Entered {
            admission,
            peer,
            ip,
        })
    }

    /// Reserves one attempt for a lowercase name; also returns what a log line says about the name.
    pub(super) fn reserve(
        self: &Arc<Self>,
        name: &str,
        entered: &mut Entered<U, S>,
    ) -> Result<(Held<U, S>, String), Refusal> {
        let name_key = NameKey::from_submitted(name);
        let name_digest = self.name_digest(name_key.as_str());
        let reserved = self
            .throttle()
            .try_reserve(self.now(), &name_key, &entered.peer);
        match reserved {
            Ok(r) => Ok((Held::new(Arc::clone(self), r), name_digest)),
            Err(r) => {
                // A capacity refusal is the server's own limit: uncharged. Any other scope charges.
                if r.scope == Scope::Capacity {
                    entered.admission.disarm();
                }
                Err(Box::new(self.refused(r, entered.ip, Some(&name_digest))))
            }
        }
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

/// Reads the body under the 2 s deadline and the limit. The caller's armed
/// [`LoginAdmission`](super::admission::LoginAdmission) charges every end without a
/// verification (section 5.1), so a failure here records nothing itself.
pub(super) async fn read_body(req: Request, max_body: usize) -> Result<axum::body::Bytes, Early> {
    let read = tokio::time::timeout(BODY_DEADLINE, to_bytes(req.into_body(), max_body));
    match read.await {
        Ok(Ok(bytes)) => Ok(bytes),
        Ok(Err(e)) if read_failure(&e) == StatusCode::PAYLOAD_TOO_LARGE => Err(Early::TooLarge),
        Ok(Err(_)) => Err(Early::BodyBroken),
        Err(_) => Err(Early::BodyTimeout),
    }
}

/// The parsed body, or `None` for the `400`.
fn parse_body(bytes: &[u8]) -> Option<(String, SecretString)> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Raw {
        username: String,
        password: String,
    }
    let raw: Raw = super::parse_object(bytes)?;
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
    let origin = logged_origin(req.headers());
    if let Err(reason) = svc.check_head(req.headers(), ip, MAX_LOGIN_BODY) {
        return svc.refuse_early(reason, ip, &origin);
    }
    // The login ignores every credential, but a single valid session cookie is revoked inside
    // the insert transaction (section 3.5).
    let revoke = read_session_cookie(req.headers(), svc.cookie).map(|id| digest(&id));
    let mut entered = match svc.enter(ip) {
        Ok(e) => e,
        Err(refusal) => return *refusal,
    };
    let bytes = match read_body(req, MAX_LOGIN_BODY).await {
        Ok(b) => b,
        Err(reason) => return svc.refuse_early(reason, ip, &origin),
    };
    let Some((username, password)) = parse_body(&bytes) else {
        return svc.refuse_early(Early::BodyNotALogin, ip, &origin);
    };
    let lowered = username.trim().to_ascii_lowercase();
    // Reserve before the user scan, so a flood cannot make every attempt pay for the store first.
    let (reservation, name_digest) = match svc.reserve(&lowered, &mut entered) {
        Ok(r) => r,
        Err(refusal) => return *refusal,
    };
    let Entered {
        mut admission, ip, ..
    } = entered;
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
        purpose: Purpose::Login { revoke },
        name_digest,
        peer: ip,
    };
    respond(&svc, job::run(&svc, job).await)
}

fn respond<U, S>(svc: &SessionService<U, S>, outcome: Outcome) -> Response {
    match outcome {
        Outcome::Granted(g) => granted(svc, &g),
        // One answer for every cause; `Confirmed` is no outcome of a login.
        Outcome::WrongPassword | Outcome::UserChanged | Outcome::Confirmed => super::unauthorized(),
        Outcome::Unavailable => unavailable(),
    }
}

/// The answer with a new session: the bootstrap, its cookie and a fresh check, because the password
/// was just asked. Without a random source the page has to ask again.
pub(super) fn granted<U, S>(svc: &SessionService<U, S>, g: &Granted) -> Response {
    let cookie = svc.session_cookie(&g.id, &g.record, g.record.created_at);
    let mut body: Bootstrap = svc.bootstrap(&g.user, &g.id, &g.record);
    body.fresh = svc.fresh.grant(&g.record.digest, g.user.id).ok();
    bootstrap_response(body, Some(cookie))
}
