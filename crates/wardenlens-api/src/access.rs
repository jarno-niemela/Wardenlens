//! The route table: the one place a route's access is stated (ADR 0009 section 6.2, SEC-10).
//!
//! [`ROUTES`] maps `(method, path pattern)` to the [`Access`] a caller needs, to the [`Csrf`]
//! rule of a cookie caller, to what a user reaches who must change the password
//! ([`WhileMustChange`]) and to whether a fresh check is needed (ADR 0020 section 5). The authentication layer (`auth`) consults it for every request under
//! `/api/`. The row is chosen by the path pattern the **router** matched (`MatchedPath`, which
//! prefers a static segment over `{param}` exactly as routing does), never by a second matcher
//! of ours, so a router route and its row cannot disagree. A route the router matched that has
//! no row at all is `403` (never "viewer by default"); a request the router did not match is
//! `404` after authentication and is never forwarded.
//!
//! The transport-class column of the ADR is not here: it belongs to the live-video routes
//! (ADR 0008), which do not exist yet and add the column with their first row. The clip and recap
//! rows are the first `Head::Reject` ones.

use axum::http::Method;
use wardenlens_core::user::Role;

use WhileMustChange::{Closed, Open};

/// What a caller needs to reach a route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    /// No credential: the credential headers are ignored entirely.
    Public,
    /// Any authenticated principal, a session or a token; an admin can do everything a viewer can.
    Viewer,
    /// Role `admin`, by session or by token.
    Admin,
    /// A session of any role; a bearer token gets `403` (the caller's own preferences, logout).
    SessionViewer,
    /// A session of an admin; a bearer token gets `403` whatever its role (the user routes).
    SessionAdmin,
}

/// Whether a session reaches the route while its user must change a generated password (ADR 0020
/// section 4). It has no default: each row says it. A bearer token is not affected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WhileMustChange {
    /// What is needed to change it, to log out, or to learn that it must be changed.
    Open,
    /// `403 password_change_required`.
    Closed,
}

/// What a cookie-authenticated request to the route must prove beyond the cookie.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Csrf {
    /// The `X-Wardenlens-Csrf` header is required (unsafe methods and the media `GET`s of ADR 0008).
    Always,
    /// No CSRF header; `Origin`, when present, must still be allowed.
    Never,
    /// A WebSocket upgrade: `Origin` is required, there is no CSRF header on an upgrade.
    OriginOnly,
}

/// What a `HEAD` request to a row's path does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Head {
    /// The `HEAD` has the verdict of the `GET` row of the same path.
    Inherit,
    /// `405`, so a framework mapping `HEAD` to the `GET` handler can never open a stream.
    Reject,
}

/// One row of the route table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Row {
    pub(crate) method: Method,
    /// The path as the router spells it: `{name}` stands for one non-empty segment.
    pub(crate) path: &'static str,
    pub(crate) access: Access,
    pub(crate) csrf: Csrf,
    pub(crate) head: Head,
    /// Whether a request on this row advances the session's `last_seen`. `false` only for the
    /// logout, whose row is deleted by the handler.
    pub(crate) touches: bool,
    pub(crate) while_must_change: WhileMustChange,
    /// Whether the request must carry the token of a fresh check (ADR 0020 section 5).
    pub(crate) fresh: bool,
}

const fn row(
    method: Method,
    path: &'static str,
    access: Access,
    csrf: Csrf,
    while_must_change: WhileMustChange,
) -> Row {
    Row {
        method,
        path,
        access,
        csrf,
        head: Head::Inherit,
        touches: true,
        while_must_change,
        fresh: false,
    }
}

/// A row whose request does not keep the session alive (the logout).
const fn row_without_touch(
    method: Method,
    path: &'static str,
    access: Access,
    csrf: Csrf,
    while_must_change: WhileMustChange,
) -> Row {
    let mut row = row(method, path, access, csrf, while_must_change);
    row.touches = false;
    row
}

/// A route that gives or takes the access of other people: an admin's session, the CSRF header and
/// a fresh check.
const fn user_change_row(method: Method, path: &'static str) -> Row {
    let mut row = row(method, path, Access::SessionAdmin, Csrf::Always, Closed);
    row.fresh = true;
    row
}

/// A media `GET` that opens a stream: a cookie caller needs the CSRF header, and a `HEAD` is `405`
/// (ADR 0008 section 4), so a framework mapping `HEAD` to the handler can never take a stream.
const fn stream_row(path: &'static str) -> Row {
    Row {
        method: Method::GET,
        path,
        access: Access::Viewer,
        csrf: Csrf::Always,
        head: Head::Reject,
        touches: true,
        while_must_change: Closed,
        fresh: false,
    }
}

/// The live video WebSocket upgrade (ADR 0008 sections 5 and 6 rule 2): a cookie caller must send
/// an allowed `Origin` (a browser cannot set a header on a `WebSocket`), a bearer caller may omit
/// it, and a `HEAD` is `405` so a framework mapping it to the handler can never take a stream.
const fn ws_stream_row(path: &'static str) -> Row {
    Row {
        method: Method::GET,
        path,
        access: Access::Viewer,
        csrf: Csrf::OriginOnly,
        head: Head::Reject,
        touches: true,
        while_must_change: Closed,
        fresh: false,
    }
}

/// Every route of the API. Adding a route means adding its row here.
pub(crate) const ROUTES: &[Row] = &[
    row(
        Method::GET,
        "/api/v1/health",
        Access::Public,
        Csrf::Never,
        Open,
    ),
    row(
        Method::POST,
        "/api/v1/session",
        Access::Public,
        Csrf::Never,
        Open,
    ),
    row(
        Method::GET,
        "/api/v1/session",
        Access::SessionViewer,
        Csrf::Never,
        Open,
    ),
    row_without_touch(
        Method::DELETE,
        "/api/v1/session",
        Access::SessionViewer,
        Csrf::Always,
        Open,
    ),
    row(
        Method::GET,
        "/api/v1/me/preferences",
        Access::SessionViewer,
        Csrf::Never,
        Closed,
    ),
    row(
        Method::PUT,
        "/api/v1/me/preferences",
        Access::SessionViewer,
        Csrf::Always,
        Closed,
    ),
    // The fresh check and the caller's own password, keys and passkeys (ADR 0020 sections 4, 5).
    row(
        Method::POST,
        "/api/v1/session/verify",
        Access::SessionViewer,
        Csrf::Always,
        Open,
    ),
    row(
        Method::POST,
        "/api/v1/me/password",
        Access::SessionViewer,
        Csrf::Always,
        Open,
    ),
    row(
        Method::GET,
        "/api/v1/me/keys",
        Access::SessionViewer,
        Csrf::Never,
        Open,
    ),
    row(
        Method::GET,
        "/api/v1/me/passkeys",
        Access::SessionViewer,
        Csrf::Never,
        Open,
    ),
    // Users (ADR 0020 section 4): no API key, whatever its role.
    row(
        Method::GET,
        "/api/v1/users",
        Access::SessionAdmin,
        Csrf::Never,
        Closed,
    ),
    row(
        Method::GET,
        "/api/v1/users/{id}/access",
        Access::SessionAdmin,
        Csrf::Never,
        Closed,
    ),
    user_change_row(Method::POST, "/api/v1/users"),
    user_change_row(Method::PATCH, "/api/v1/users/{id}"),
    user_change_row(Method::DELETE, "/api/v1/users/{id}"),
    user_change_row(Method::POST, "/api/v1/users/{id}/password"),
    row(
        Method::GET,
        "/api/v1/openapi.json",
        Access::Viewer,
        Csrf::Never,
        Closed,
    ),
    row(
        Method::GET,
        "/api/v1/cameras",
        Access::Viewer,
        Csrf::Never,
        Closed,
    ),
    row(
        Method::GET,
        "/api/v1/cameras/{id}",
        Access::Viewer,
        Csrf::Never,
        Closed,
    ),
    row(
        Method::GET,
        "/api/v1/recordings",
        Access::Viewer,
        Csrf::Never,
        Closed,
    ),
    // A media `GET` (ADR 0008 section 6 rule 1): a cookie caller must send the CSRF header.
    row(
        Method::GET,
        "/api/v1/recordings/{id}/file",
        Access::Viewer,
        Csrf::Always,
        Closed,
    ),
    // Live video (ADR 0008 section 4) and the clip and recap routes (section 10): media `GET`s
    // whose `HEAD` is refused.
    // The motion mask (ADR 0017 section 8): any user sees it, an admin changes it.
    row(
        Method::GET,
        "/api/v1/cameras/{id}/motion-mask",
        Access::Viewer,
        Csrf::Never,
        Closed,
    ),
    row(
        Method::PUT,
        "/api/v1/cameras/{id}/motion-mask",
        Access::Admin,
        Csrf::Always,
        Closed,
    ),
    stream_row("/api/v1/cameras/{id}/live"),
    ws_stream_row("/api/v1/cameras/{id}/live/ws"),
    stream_row("/api/v1/cameras/{id}/clip"),
    stream_row("/api/v1/cameras/{id}/recap"),
    // The live discovery document (ADR 0008 sections 6 rule 1 and 8): an HTTP route of the live
    // set, so a cookie caller needs the CSRF header. It opens no stream, so its `HEAD` is the
    // verdict of the `GET` row.
    row(
        Method::GET,
        "/api/v1/live/capabilities",
        Access::Viewer,
        Csrf::Always,
        Closed,
    ),
    row(
        Method::GET,
        "/api/v1/storage",
        Access::Viewer,
        Csrf::Never,
        Closed,
    ),
    row(
        Method::GET,
        "/api/v1/events",
        Access::Viewer,
        Csrf::Never,
        Closed,
    ),
    // A user's word on an event (ADR 0017 section 8).
    row(
        Method::POST,
        "/api/v1/events/{id}/verdict",
        Access::Admin,
        Csrf::Always,
        Closed,
    ),
    // The event WebSocket upgrade (ADR 0007 section 9, ADR 0009 rule R1): a cookie caller must
    // send an allowed `Origin` (a browser cannot set a header on a `WebSocket`), a bearer caller
    // may omit it.
    row(
        Method::GET,
        "/api/v1/events/ws",
        Access::Viewer,
        Csrf::OriginOnly,
        Closed,
    ),
];

/// What the table says about one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Resolved<'a> {
    /// The request is a listed `(method, path)` (a `HEAD` resolves to its `GET` row).
    Row(&'a Row),
    /// The router matched a path the table has no row for at all: `403`.
    NoRow,
    /// The path is listed but not for this method; `allow` is the `Allow` header value and
    /// `public` is true when every row of the path is `Public` (so there is nothing to learn
    /// from the answer and no credential is needed for it).
    MethodNotAllowed { allow: String, public: bool },
}

/// Looks `(method, matched path pattern)` up in `table`. `matched` is the pattern the router
/// matched, spelled as in the table.
pub(crate) fn resolve<'a>(table: &'a [Row], method: &Method, matched: &str) -> Resolved<'a> {
    let on_path = || table.iter().filter(|r| r.path == matched);
    let want_head = *method == Method::HEAD;
    let found = on_path().find(|r| {
        if want_head {
            r.method == Method::GET && r.head == Head::Inherit
        } else {
            r.method == *method
        }
    });
    if let Some(r) = found {
        return Resolved::Row(r);
    }
    let mut allow: Vec<&str> = Vec::new();
    let public = on_path().all(|r| r.access == Access::Public);
    for r in on_path() {
        let name = r.method.as_str();
        if !allow.contains(&name) {
            allow.push(name);
        }
        if r.method == Method::GET && r.head == Head::Inherit && !allow.contains(&"HEAD") {
            allow.push("HEAD");
        }
    }
    if allow.is_empty() {
        Resolved::NoRow
    } else {
        Resolved::MethodNotAllowed {
            allow: allow.join(", "),
            public,
        }
    }
}

/// Whether `role` may reach a row of `access` by `session` (true) or by token (false).
pub(crate) fn permits(access: Access, role: Role, session: bool) -> bool {
    match access {
        Access::Public | Access::Viewer => true,
        Access::Admin => role == Role::Admin,
        Access::SessionViewer => session,
        Access::SessionAdmin => session && role == Role::Admin,
    }
}

/// A method that changes state (ADR 0009 section 4.2): `Origin` and the CSRF header are required
/// of a cookie caller whatever the row says.
pub(crate) fn is_unsafe(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}

#[cfg(test)]
mod tests;
