//! `POST /api/v1/session`: the login (ADR 0009 sections 2.4, 2.5, 3.5, 4.4, 5).
//!
//! The order of a request: head checks that cost the server nothing (`Origin`, transport,
//! `Content-Type`, `Content-Length`), the peer peek, the body read under its own deadline and
//! limit, the throttle reservation, then **one spawned task that owns the outcome**: it takes the
//! hash units, verifies on the blocking pool, rehashes best effort, inserts the session
//! conditionally and records the result in the throttle, whatever the client does. The request
//! future only waits for it (10 s at most).

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::SessionUsers;
use axum::body::to_bytes;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use secrecy::SecretString;
use serde::Deserialize;
use tokio::sync::{OwnedSemaphorePermit, oneshot};
use utoipa::ToSchema;
use wardenlens_core::auth_store::{ChangeOutcome, SessionStore};
use wardenlens_core::session::{
    InsertOutcome, LoginInsert, SessionDigest, SessionId, SessionRecord,
};
use wardenlens_core::throttle::{Commit, NameKey, Peer, Refused, Reservation, Scope};
use wardenlens_core::time::Timestamp;
use wardenlens_core::user::{UserRecord, Username};

use super::{
    BODY_DEADLINE, Bootstrap, HASH_WAIT, JOB_DEADLINE, MAX_HASH_WAITERS, MAX_LOGIN_BODY, Refusal,
    STORE_STEP, SessionService, bootstrap_response, too_many, unavailable,
};
use crate::error::{ErrorBody, coded_response, error_response};
use crate::password::Verdict;
use crate::session_codec::{digest, new_session_id, read_session_cookie};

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

/// Why a login ended without a session. Each is the same wire answer where the ADR says so.
enum Outcome {
    Granted(Box<Granted>),
    /// A wrong or unknown credential, a disabled user, or a user changed since the verify.
    Unauthorized,
    /// A server-side failure or a full queue: never a counted failure.
    Unavailable,
}

struct Granted {
    id: SessionId,
    user: UserRecord,
    record: SessionRecord,
}

/// What the spawned task owns.
struct Job {
    reservation: Reservation,
    user: Option<UserRecord>,
    password: SecretString,
    revoke: Option<SessionDigest>,
    name_digest: String,
    peer: IpAddr,
}

fn peer_ip(req: &Request) -> Option<IpAddr> {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip())
}

fn is_json(headers: &HeaderMap) -> bool {
    let mut it = headers.get_all(CONTENT_TYPE).iter();
    let (Some(v), None) = (it.next(), it.next()) else {
        return false;
    };
    let Ok(text) = v.to_str() else {
        return false;
    };
    let essence = text.split(';').next().unwrap_or_default().trim();
    essence.eq_ignore_ascii_case("application/json")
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

    fn now(&self) -> Timestamp {
        self.clock.now()
    }

    /// One failure in the peer scope only (the unverified-login charge of section 5.1).
    fn charge_peer(&self, peer: &Peer) {
        let now = self.now();
        self.throttle().record_peer_failure(now, peer.key());
    }

    /// Reads the body under the 2 s deadline and the 4 KiB limit. Every end without a
    /// verification is charged to the peer scope.
    async fn read_body(&self, req: Request, peer: &Peer) -> Result<axum::body::Bytes, Refusal> {
        let read = tokio::time::timeout(BODY_DEADLINE, to_bytes(req.into_body(), MAX_LOGIN_BODY));
        let failure = match read.await {
            Ok(Ok(bytes)) => return Ok(bytes),
            Ok(Err(_)) => StatusCode::PAYLOAD_TOO_LARGE,
            Err(_) => StatusCode::REQUEST_TIMEOUT,
        };
        self.charge_peer(peer);
        Err(Box::new(error_response(failure)))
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
        let all = self.users.list().await.map_err(|e| {
            tracing::error!(cause = %e, "login could not read the users");
        })?;
        Ok(all.into_iter().find(|u| u.name.as_str() == name.as_str()))
    }

    /// Takes `units` hash units: at once, or waiting at most 2 s with at most 4 others waiting.
    async fn acquire_units(&self, units: u32) -> Option<OwnedSemaphorePermit> {
        if let Ok(p) = Arc::clone(&self.units).try_acquire_many_owned(units) {
            return Some(p);
        }
        if self.waiting.fetch_add(1, Ordering::SeqCst) >= MAX_HASH_WAITERS {
            self.waiting.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        let waited =
            tokio::time::timeout(HASH_WAIT, Arc::clone(&self.units).acquire_many_owned(units))
                .await;
        self.waiting.fetch_sub(1, Ordering::SeqCst);
        waited.ok()?.ok()
    }

    fn commit(&self, r: Reservation, how: Resolution) {
        let now = self.now();
        let mut t = self.throttle();
        let commit = match how {
            Resolution::Failure => t.commit_failure(r, now),
            Resolution::Success => t.commit_success(r, now),
            Resolution::Release => t.release(r, now),
        };
        if commit == Commit::Late {
            tracing::warn!("a login reservation expired before its outcome");
        }
    }
}

#[derive(Clone, Copy)]
enum Resolution {
    Failure,
    Success,
    Release,
}

/// The task that owns a login's outcome (ADR 0009 section 5.2, "cancellation").
async fn run_login<U, S>(svc: Arc<SessionService<U, S>>, job: Job) -> Outcome
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    let Job {
        reservation,
        user,
        password,
        revoke,
        name_digest,
        peer,
    } = job;
    // A disabled user is verified against the dummy like an unknown one.
    let usable = user.as_ref().filter(|u| !u.disabled);
    let stored = usable.map(|u| u.password_hash.clone());
    let Some(permit) = svc
        .acquire_units(svc.codec.units_for(stored.as_ref()))
        .await
    else {
        svc.commit(reservation, Resolution::Release);
        return Outcome::Unavailable;
    };
    let codec = Arc::clone(&svc.codec);
    let old = stored.clone();
    let verdict = tokio::task::spawn_blocking(move || {
        let v = codec.verify(old.as_ref(), &password);
        // The units go back after the last hash, before any store step.
        drop(permit);
        v
    })
    .await;
    let Ok(verdict) = verdict else {
        svc.commit(reservation, Resolution::Release);
        return Outcome::Unavailable;
    };
    let (Verdict::Match { rehash }, Some(user), Some(old)) = (verdict, usable, stored) else {
        svc.commit(reservation, Resolution::Failure);
        if svc.sample_failure() {
            tracing::warn!(%peer, %name_digest, "login failed (sampled)");
        }
        return Outcome::Unauthorized;
    };
    if let Some(new) = rehash {
        rehash_best_effort(&svc, user, &old, &new).await;
    }
    insert_session(&svc, reservation, user.clone(), revoke, &name_digest, peer).await
}

/// The rehash never changes the answer: any failure is logged and ignored (section 5.2).
async fn rehash_best_effort<U, S>(
    svc: &SessionService<U, S>,
    user: &UserRecord,
    old: &wardenlens_core::user::PasswordHash,
    new: &wardenlens_core::user::PasswordHash,
) where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    match tokio::time::timeout(STORE_STEP, svc.users.rehash_password(&user.name, old, new)).await {
        Ok(Ok(ChangeOutcome::Changed)) => tracing::info!("password hash upgraded on login"),
        Ok(Ok(ChangeOutcome::NotFound)) => tracing::info!("rehash skipped: the hash had changed"),
        Ok(Err(e)) => tracing::warn!(cause = %e, "rehash on login failed; ignored"),
        Err(_) => tracing::warn!("rehash on login timed out; ignored"),
    }
}

async fn insert_session<U, S>(
    svc: &SessionService<U, S>,
    reservation: Reservation,
    user: UserRecord,
    revoke: Option<SessionDigest>,
    name_digest: &str,
    peer: IpAddr,
) -> Outcome
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    let now = svc.now();
    let started = new_session_id()
        .ok()
        .zip(wardenlens_core::time::UnixMs::new(now.as_unix_millis()).ok());
    let Some((id, at)) = started else {
        svc.commit(reservation, Resolution::Release);
        return Outcome::Unavailable;
    };
    let Ok(record) = SessionRecord::start(digest(&id), user.id, at, &svc.cfg.limits) else {
        svc.commit(reservation, Resolution::Release);
        return Outcome::Unavailable;
    };
    let login = LoginInsert {
        session: record.clone(),
        expected_password_changed_at: user.password_changed_at,
        revoke,
    };
    let inserted = tokio::time::timeout(
        STORE_STEP,
        svc.sessions.insert_for_login(&login, at, &svc.cfg.limits),
    )
    .await;
    match inserted {
        Ok(Ok(InsertOutcome::Inserted)) => {
            svc.commit(reservation, Resolution::Success);
            tracing::info!(%peer, %name_digest, "login succeeded");
            Outcome::Granted(Box::new(Granted { id, user, record }))
        }
        Ok(Ok(InsertOutcome::UserChanged)) => {
            svc.commit(reservation, Resolution::Failure);
            Outcome::Unauthorized
        }
        Ok(Err(e)) => {
            tracing::error!(cause = %e, "login could not store the session");
            svc.commit(reservation, Resolution::Release);
            Outcome::Unavailable
        }
        Err(_) => {
            tracing::error!("login session insert timed out");
            svc.commit(reservation, Resolution::Release);
            Outcome::Unavailable
        }
    }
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
    // The login ignores every credential, but a single valid session cookie is revoked inside
    // the insert transaction (section 3.5).
    let revoke = read_session_cookie(req.headers(), svc.cookie).map(|id| digest(&id));
    let peer_addr = ip.unwrap_or(IpAddr::from([0, 0, 0, 0]));
    let peer = Peer::new(peer_addr);
    // The admission peek: a peer key already at its hard limit is refused before the body.
    let peeked = svc.throttle().peek_peer(svc.now(), peer.key());
    if let Err(r) = peeked {
        return svc.refused(r, peer_addr, None);
    }
    let bytes = match svc.read_body(req, &peer).await {
        Ok(b) => b,
        Err(resp) => return *resp,
    };
    let Some((username, password)) = parse_body(&bytes) else {
        svc.charge_peer(&peer);
        return error_response(StatusCode::BAD_REQUEST);
    };
    let lowered = username.to_ascii_lowercase();
    let name_key = NameKey::from_submitted(&lowered);
    let name_digest = svc.name_digest(name_key.as_str());
    let Ok(user) = svc.find_user(&lowered).await else {
        return unavailable();
    };
    let reserved = svc.throttle().try_reserve(svc.now(), &name_key, &peer);
    let reservation = match reserved {
        Ok(r) => r,
        Err(r) => {
            if r.scope != Scope::Capacity {
                svc.charge_peer(&peer);
            }
            return svc.refused(r, peer_addr, Some(&name_digest));
        }
    };
    let job = Job {
        reservation,
        user,
        password,
        revoke,
        name_digest,
        peer: peer_addr,
    };
    let (tx, rx) = oneshot::channel();
    let task_svc = Arc::clone(&svc);
    tokio::spawn(async move {
        let outcome = run_login(task_svc, job).await;
        // The client may have gone; the outcome is already recorded.
        let _ = tx.send(outcome);
    });
    match tokio::time::timeout(JOB_DEADLINE, rx).await {
        Ok(Ok(outcome)) => respond(&svc, outcome),
        _ => unavailable(),
    }
}

fn respond<U, S>(svc: &SessionService<U, S>, outcome: Outcome) -> Response {
    match outcome {
        Outcome::Granted(g) => {
            let cookie = svc.new_cookie(&g.id, &g.record);
            let body: Bootstrap = svc.bootstrap(&g.user, &g.id, &g.record);
            bootstrap_response(body, Some(cookie))
        }
        Outcome::Unauthorized => super::unauthorized(None),
        Outcome::Unavailable => unavailable(),
    }
}
