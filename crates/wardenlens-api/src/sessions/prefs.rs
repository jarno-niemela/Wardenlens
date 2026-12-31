//! `GET` and `PUT /api/v1/me/preferences`: the caller's own UI preferences, validated by core.

use std::sync::Arc;

use super::SessionUsers;
use axum::Json;
use axum::body::to_bytes;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use serde::Serialize;
use utoipa::ToSchema;
use wardenlens_core::auth_store::{ChangeOutcome, SessionStore};
use wardenlens_core::preferences::{PREFERENCES_MAX_BYTES, UiPreferences};
use wardenlens_core::time::UnixMs;

use super::{SessionService, is_json, no_store, read_failure, unauthorized, unavailable};
use crate::auth::session_of;
use crate::error::{ErrorBody, coded_response, error_response};

/// A user's UI preferences. Every field is optional on `PUT` (a missing one is its default) and
/// out-of-range values are refused with `422`.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct Preferences {
    /// Most tiles in the live grid, 1 to 16.
    grid_max: u8,
    /// Smallest tile width, CSS pixels, 160 to 1280.
    tile_min_width: u16,
    /// Smallest tile height, CSS pixels, 90 to 720.
    tile_min_height: u16,
    /// How far "recent motion" looks back, minutes, 1 to 120.
    recent_motion_minutes: u16,
    /// Recap playback speed, 1 to 8.
    recap_speed: u8,
}

impl From<UiPreferences> for Preferences {
    fn from(p: UiPreferences) -> Self {
        Self {
            grid_max: p.grid_max(),
            tile_min_width: p.tile_min_width(),
            tile_min_height: p.tile_min_height(),
            recent_motion_minutes: p.recent_motion_minutes(),
            recap_speed: p.recap_speed(),
        }
    }
}

fn json_prefs(p: UiPreferences) -> Response {
    let mut resp = Json(Preferences::from(p)).into_response();
    no_store(&mut resp);
    resp
}

/// The caller's preferences; the defaults for a user who never saved any.
#[utoipa::path(
    get,
    path = "/api/v1/me/preferences",
    responses(
        (status = 200, description = "The preferences", body = Preferences),
        (status = 401, description = "No valid session", body = ErrorBody),
        (status = 403, description = "`origin_not_allowed` or `csrf_failed` (a `Sec-Fetch-Site` that is not `same-origin` or `none`)", body = ErrorBody),
        (status = 503, description = "Unavailable; `Retry-After: 5`", body = ErrorBody)
    ),
    security(("session_cookie" = []))
)]
pub(crate) async fn get_preferences<U, S>(
    State(_): State<Arc<SessionService<U, S>>>,
    req: Request,
) -> Response
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    let a = match session_of(&req) {
        Ok(a) => a,
        Err(resp) => return *resp,
    };
    json_prefs(a.user.preferences)
}

/// Replaces the caller's preferences.
#[utoipa::path(
    put,
    path = "/api/v1/me/preferences",
    request_body(content = Preferences, content_type = "application/json"),
    responses(
        (status = 200, description = "Saved; the stored preferences", body = Preferences),
        (status = 400, description = "Not JSON of the right shape (unknown or duplicate key, wrong type)", body = ErrorBody),
        (status = 401, description = "No valid session", body = ErrorBody),
        (status = 403, description = "`csrf_failed` or `origin_not_allowed`", body = ErrorBody),
        (status = 413, description = "Body over 2 KiB", body = ErrorBody),
        (status = 415, description = "Not `application/json`", body = ErrorBody),
        (status = 422, description = "A value is out of range, not an integer that fits `i64`, or JSON `null` (`invalid_preferences`)", body = ErrorBody),
        (status = 503, description = "Unavailable; `Retry-After: 5`", body = ErrorBody)
    ),
    security(("session_cookie" = []))
)]
pub(crate) async fn put_preferences<U, S>(
    State(svc): State<Arc<SessionService<U, S>>>,
    req: Request,
) -> Response
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    let a = match session_of(&req) {
        Ok(a) => a,
        Err(resp) => return *resp,
    };
    if !is_json(req.headers()) {
        return error_response(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    let bytes = match to_bytes(req.into_body(), PREFERENCES_MAX_BYTES).await {
        Ok(b) => b,
        Err(e) => return error_response(read_failure(&e)),
    };
    // A wrong shape or type is a `400`; a number core refuses (or that does not fit the field's
    // type) is a `422`. Validation is core's `UiPreferences::new`, not a copy of its ranges.
    // serde would also accept a positional array for a struct; only an object is preferences.
    let object = bytes.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{');
    let wire = object
        .then(|| serde_json::from_slice::<Wire>(&bytes).ok())
        .flatten();
    let Some(wire) = wire else {
        return error_response(StatusCode::BAD_REQUEST);
    };
    let Some(prefs) = wire.validate() else {
        return coded_response(StatusCode::UNPROCESSABLE_ENTITY, "invalid_preferences");
    };
    let Ok(now) = UnixMs::new(svc.now().as_unix_millis()) else {
        return unavailable();
    };
    let saved = svc
        .users
        .set_preferences(&a.session.digest, a.user.id, &prefs, now);
    match saved.await {
        Ok(ChangeOutcome::Changed) => json_prefs(prefs),
        Ok(ChangeOutcome::NotFound) => unauthorized(Some(svc.clearing())),
        Err(e) => {
            tracing::error!(cause = %e, "preferences could not be saved");
            unavailable()
        }
    }
}

/// One value of the request: absent (its default), an integer, a number that is not an `i64`
/// (a float, or an integer beyond `i64`: out of range, `422`) or JSON `null` (refused, `422`: a
/// client must omit a key to get its default). A string, a boolean, an array or an object is a
/// parse error, `400`.
///
/// RUSTSEC-2026-0649: `RawValue` read from a `serde_json::Map`/`Value` skips validation. A `Slot`
/// is only ever fed by `serde_json::from_slice` on the request bytes (`put_preferences`), the
/// text deserializer, never a `Value`/`Map`, so the advisory does not apply; the route test
/// `the_serde_json_private_rawvalue_key_is_400_in_every_position` pins it.
#[derive(Default)]
enum Slot {
    #[default]
    Absent,
    Int(i64),
    OutOfRange,
    Null,
}

impl<'de> serde::Deserialize<'de> for Slot {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        // The raw text, so that no spelling of a number can fail inside the number parser (a
        // literal like `1e400` is a parse error there, but a client error of this route: `422`).
        let raw = <Box<serde_json::value::RawValue> as serde::Deserialize>::deserialize(d)?;
        let text = raw.get();
        match text.bytes().next() {
            Some(b'n') => Ok(Self::Null),
            Some(b'-' | b'0'..=b'9') => Ok(text.parse::<i64>().map_or(Self::OutOfRange, Self::Int)),
            _ => Err(D::Error::custom("expected a number")),
        }
    }
}

/// The request shape: every key optional (a missing one is its default), numbers read wide enough
/// that "out of range" is `422` and not a parse error.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    #[serde(default)]
    grid_max: Slot,
    #[serde(default)]
    tile_min_width: Slot,
    #[serde(default)]
    tile_min_height: Slot,
    #[serde(default)]
    recent_motion_minutes: Slot,
    #[serde(default)]
    recap_speed: Slot,
}

impl Wire {
    /// `None` when a value does not fit its field, is `null`, or core refuses it.
    fn validate(&self) -> Option<UiPreferences> {
        let d = UiPreferences::default();
        UiPreferences::new(
            narrow(&self.grid_max, d.grid_max())?,
            narrow(&self.tile_min_width, d.tile_min_width())?,
            narrow(&self.tile_min_height, d.tile_min_height())?,
            narrow(&self.recent_motion_minutes, d.recent_motion_minutes())?,
            narrow(&self.recap_speed, d.recap_speed())?,
        )
        .ok()
    }
}

fn narrow<T: TryFrom<i64>>(given: &Slot, default: T) -> Option<T> {
    match given {
        Slot::Absent => Some(default),
        Slot::Int(v) => T::try_from(*v).ok(),
        Slot::OutOfRange | Slot::Null => None,
    }
}
