//! The route table: the one place a route's access is stated (ADR 0009 section 6.2, SEC-10).
//!
//! [`ROUTES`] maps `(method, path pattern)` to the [`Access`] a caller needs and to the [`Csrf`]
//! rule of a cookie caller. The authentication layer (`auth`) consults it for every request under
//! `/api/` and never forwards a request that the table does not name, so a route added to the
//! router without a row is unreachable (`403`), never "viewer by default". The match is done here,
//! on the request path, not by the router: a path the matcher misses is answered `404` by the
//! layer itself and never reaches a handler, so a difference between the two matchers can make a
//! request fail but cannot let one past a check.
//!
//! The transport-class column of the ADR is not here: it belongs to the live-video routes
//! (ADR 0008), which do not exist yet and add the column with their first row.

use axum::http::Method;
use wardenlens_core::user::Role;

/// What a caller needs to reach a route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    /// No credential: the credential headers are ignored entirely.
    Public,
    /// Any authenticated principal, a session or a token; an admin can do everything a viewer can.
    Viewer,
    /// Role `admin`, by session or by token.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the camera and vendor-account routes of ADR 0012 add the first admin rows"
        )
    )]
    Admin,
    /// A session of any role; a bearer token gets `403` (the caller's own preferences, logout).
    SessionViewer,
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
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the media rows of ADR 0008 (live, clip, recap) are the first to use it"
        )
    )]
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
}

const fn row(method: Method, path: &'static str, access: Access, csrf: Csrf) -> Row {
    Row {
        method,
        path,
        access,
        csrf,
        head: Head::Inherit,
    }
}

/// Every route of the API. Adding a route means adding its row here.
pub(crate) const ROUTES: &[Row] = &[
    row(Method::GET, "/api/v1/health", Access::Public, Csrf::Never),
    row(Method::POST, "/api/v1/session", Access::Public, Csrf::Never),
    row(
        Method::GET,
        "/api/v1/session",
        Access::SessionViewer,
        Csrf::Never,
    ),
    row(
        Method::DELETE,
        "/api/v1/session",
        Access::SessionViewer,
        Csrf::Always,
    ),
    row(
        Method::GET,
        "/api/v1/me/preferences",
        Access::SessionViewer,
        Csrf::Never,
    ),
    row(
        Method::PUT,
        "/api/v1/me/preferences",
        Access::SessionViewer,
        Csrf::Always,
    ),
    row(
        Method::GET,
        "/api/v1/openapi.json",
        Access::Viewer,
        Csrf::Never,
    ),
    row(Method::GET, "/api/v1/cameras", Access::Viewer, Csrf::Never),
    row(
        Method::GET,
        "/api/v1/cameras/{id}",
        Access::Viewer,
        Csrf::Never,
    ),
    row(
        Method::GET,
        "/api/v1/recordings",
        Access::Viewer,
        Csrf::Never,
    ),
    // A media `GET` (ADR 0008 section 6 rule 1): a cookie caller must send the CSRF header.
    row(
        Method::GET,
        "/api/v1/recordings/{id}/file",
        Access::Viewer,
        Csrf::Always,
    ),
    row(Method::GET, "/api/v1/storage", Access::Viewer, Csrf::Never),
];

/// What the table says about one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Resolved<'a> {
    /// The request is a listed `(method, path)` (a `HEAD` resolves to its `GET` row).
    Row(&'a Row),
    /// The path is listed but not for this method; `allow` is the `Allow` header value and
    /// `public` is true when every row of the path is `Public` (so there is nothing to learn
    /// from the answer and no credential is needed for it).
    MethodNotAllowed { allow: String, public: bool },
    /// No row has this path.
    NotFound,
}

/// Whether `path` is `pattern`: the same number of segments, each equal or a `{name}` wildcard
/// matching a non-empty segment. No normalisation: a trailing slash or a doubled slash is a
/// different path, as in the router.
pub(crate) fn path_matches(pattern: &str, path: &str) -> bool {
    let mut p = pattern.split('/');
    let mut q = path.split('/');
    loop {
        match (p.next(), q.next()) {
            (None, None) => return true,
            (Some(a), Some(b)) => {
                let wildcard = a.starts_with('{') && a.ends_with('}');
                if !(a == b || (wildcard && !b.is_empty())) {
                    return false;
                }
            }
            _ => return false,
        }
    }
}

/// Looks `(method, path)` up in `table`.
pub(crate) fn resolve<'a>(table: &'a [Row], method: &Method, path: &str) -> Resolved<'a> {
    let on_path = || table.iter().filter(|r| path_matches(r.path, path));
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
        Resolved::NotFound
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
