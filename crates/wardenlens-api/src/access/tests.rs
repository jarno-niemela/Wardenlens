//! The route table and its lookup (ADR 0009 section 6.2). Expected values are literal.

use axum::http::Method;
use wardenlens_core::user::Role;

use super::{
    Access, Csrf, Head, ROUTES, Resolved, Row, WhileMustChange, is_unsafe, permits, resolve,
};

fn row(method: Method, path: &'static str, head: Head) -> Row {
    Row {
        method,
        path,
        access: Access::Viewer,
        csrf: Csrf::Never,
        head,
        touches: true,
        while_must_change: super::WhileMustChange::Closed,
        fresh: false,
    }
}

#[test]
fn resolve_table() {
    let table = [
        row(Method::GET, "/a", Head::Inherit),
        row(Method::PUT, "/a", Head::Inherit),
        row(Method::GET, "/m", Head::Reject),
        row(Method::GET, "/p/{id}", Head::Inherit),
    ];
    let get = |m: Method, p: &str| resolve(&table, &m, p);
    assert_eq!(get(Method::GET, "/a"), Resolved::Row(&table[0]));
    assert_eq!(get(Method::PUT, "/a"), Resolved::Row(&table[1]));
    // A HEAD has the verdict of the GET row of the same path.
    assert_eq!(get(Method::HEAD, "/a"), Resolved::Row(&table[0]));
    assert_eq!(get(Method::HEAD, "/p/{id}"), Resolved::Row(&table[3]));
    // A HEAD on a row that rejects it is a 405 and Allow does not list HEAD.
    assert_eq!(
        get(Method::HEAD, "/m"),
        Resolved::MethodNotAllowed {
            allow: "GET".into(),
            public: false,
        }
    );
    // A listed path with an unlisted method lists the methods, HEAD after its GET.
    assert_eq!(
        get(Method::POST, "/a"),
        Resolved::MethodNotAllowed {
            allow: "GET, HEAD, PUT".into(),
            public: false,
        }
    );
    assert_eq!(
        get(Method::OPTIONS, "/p/{id}"),
        Resolved::MethodNotAllowed {
            allow: "GET, HEAD".into(),
            public: false,
        }
    );
    // The router matched a path the table does not list at all: no row (403), whatever the
    // method, and a concrete path that merely looks like a listed pattern is not that pattern.
    assert_eq!(get(Method::GET, "/nope"), Resolved::NoRow);
    assert_eq!(get(Method::GET, "/p/discover"), Resolved::NoRow);
    assert_eq!(get(Method::GET, "/p/x"), Resolved::NoRow);
    // A path whose rows are all public says so (nothing is learnt from refusing its method).
    let open = [Row {
        access: Access::Public,
        ..row(Method::GET, "/h", Head::Inherit)
    }];
    assert_eq!(
        resolve(&open, &Method::POST, "/h"),
        Resolved::MethodNotAllowed {
            allow: "GET, HEAD".into(),
            public: true,
        }
    );
}

#[test]
fn permission_table() {
    let cases = [
        (Access::Public, Role::Viewer, false, true),
        (Access::Viewer, Role::Viewer, true, true),
        (Access::Viewer, Role::Viewer, false, true),
        (Access::Admin, Role::Viewer, true, false),
        (Access::Admin, Role::Viewer, false, false),
        (Access::Admin, Role::Admin, true, true),
        (Access::Admin, Role::Admin, false, true),
        (Access::SessionViewer, Role::Viewer, true, true),
        (Access::SessionViewer, Role::Admin, false, false),
        (Access::SessionViewer, Role::Viewer, false, false),
        (Access::SessionAdmin, Role::Admin, true, true),
        (Access::SessionAdmin, Role::Admin, false, false),
        (Access::SessionAdmin, Role::Viewer, true, false),
        (Access::SessionAdmin, Role::Viewer, false, false),
    ];
    for (access, role, session, expected) in cases {
        assert_eq!(
            permits(access, role, session),
            expected,
            "{access:?} {role:?} {session}"
        );
    }
}

#[test]
fn unsafe_methods_are_exactly_the_four() {
    for (m, expected) in [
        (Method::GET, false),
        (Method::HEAD, false),
        (Method::OPTIONS, false),
        (Method::POST, true),
        (Method::PUT, true),
        (Method::PATCH, true),
        (Method::DELETE, true),
    ] {
        assert_eq!(is_unsafe(&m), expected, "{m}");
    }
}

#[test]
fn every_state_changing_row_requires_the_csrf_header() {
    for r in ROUTES {
        if is_unsafe(&r.method) && r.access != Access::Public {
            assert_eq!(r.csrf, Csrf::Always, "{} {}", r.method, r.path);
        }
    }
}

/// ADR 0020 section 4: what a session reaches while its user must change a generated password.
#[test]
fn only_what_changes_the_password_is_open_while_it_must_be_changed() {
    let open: Vec<_> = ROUTES
        .iter()
        .filter(|r| r.while_must_change == super::WhileMustChange::Open)
        .map(|r| (r.method.as_str(), r.path))
        .collect();
    assert_eq!(
        open,
        [
            ("GET", "/api/v1/health"),
            ("POST", "/api/v1/session"),
            ("GET", "/api/v1/session"),
            ("DELETE", "/api/v1/session"),
            ("POST", "/api/v1/session/verify"),
            ("POST", "/api/v1/me/password"),
            ("GET", "/api/v1/me/keys"),
            ("GET", "/api/v1/me/passkeys"),
        ]
    );
}

/// ADR 0020 sections 4 and 5: every user route needs an admin's session, every change of a user
/// also a fresh check, and nothing else does.
#[test]
fn the_user_routes_need_an_admins_session_and_their_changes_a_fresh_check() {
    let of = |keep: fn(&&Row) -> bool| -> Vec<(&str, &str)> {
        let rows = ROUTES.iter().filter(keep);
        rows.map(|r| (r.method.as_str(), r.path)).collect()
    };
    let changes = [
        ("POST", "/api/v1/users"),
        ("PATCH", "/api/v1/users/{id}"),
        ("DELETE", "/api/v1/users/{id}"),
        ("POST", "/api/v1/users/{id}/password"),
    ];
    let reads = [
        ("GET", "/api/v1/users"),
        ("GET", "/api/v1/users/{id}/access"),
    ];
    assert_eq!(of(|r| r.fresh), changes);
    assert_eq!(
        of(|r| r.access == Access::SessionAdmin),
        [&reads[..], &changes[..]].concat()
    );
    assert_eq!(
        of(|r| r.path.starts_with("/api/v1/users")),
        [&reads[..], &changes[..]].concat()
    );
}

#[test]
fn no_two_rows_share_a_method_and_path() {
    for (i, a) in ROUTES.iter().enumerate() {
        for b in ROUTES.iter().skip(i + 1) {
            assert!(
                !(a.method == b.method && a.path == b.path),
                "duplicate {} {}",
                a.method,
                a.path
            );
        }
    }
}

#[test]
fn the_table_has_the_adr_rows() {
    let find = |m: Method, p: &str| {
        ROUTES
            .iter()
            .find(|r| r.method == m && r.path == p)
            .unwrap()
    };
    let r = find(Method::POST, "/api/v1/session");
    assert_eq!((r.access, r.csrf), (Access::Public, Csrf::Never));
    let r = find(Method::GET, "/api/v1/health");
    assert_eq!((r.access, r.csrf), (Access::Public, Csrf::Never));
    let r = find(Method::GET, "/api/v1/session");
    assert_eq!((r.access, r.csrf), (Access::SessionViewer, Csrf::Never));
    let r = find(Method::DELETE, "/api/v1/session");
    assert_eq!((r.access, r.csrf), (Access::SessionViewer, Csrf::Always));
    let r = find(Method::PUT, "/api/v1/me/preferences");
    assert_eq!((r.access, r.csrf), (Access::SessionViewer, Csrf::Always));
    let r = find(Method::GET, "/api/v1/recordings/{id}/file");
    assert_eq!((r.access, r.csrf), (Access::Viewer, Csrf::Always));
    let r = find(Method::GET, "/api/v1/cameras");
    assert_eq!((r.access, r.csrf), (Access::Viewer, Csrf::Never));
    // The live discovery document (ADR 0008 sections 6 rule 1 and 8, #570): a viewer `GET` whose
    // cookie caller needs the CSRF header. It opens no stream, so its `HEAD` is its `GET` row's.
    let r = find(Method::GET, "/api/v1/live/capabilities");
    assert_eq!(
        (r.access, r.csrf, r.head, r.touches),
        (Access::Viewer, Csrf::Always, Head::Inherit, true)
    );
    // The event socket's upgrade (ADR 0007 section 9, ADR 0009 rule R1): a cookie caller needs an
    // allowed `Origin`; there is no CSRF header on an upgrade.
    let r = find(Method::GET, "/api/v1/events/ws");
    assert_eq!((r.access, r.csrf), (Access::Viewer, Csrf::OriginOnly));
    assert!(r.touches, "an upgrade keeps the session alive");
    let r = find(Method::POST, "/api/v1/events/{id}/verdict");
    assert_eq!((r.access, r.csrf), (Access::Admin, Csrf::Always));
    let mask = |m| find(m, "/api/v1/cameras/{id}/motion-mask");
    let r = mask(Method::GET);
    assert_eq!((r.access, r.csrf), (Access::Viewer, Csrf::Never));
    let r = mask(Method::PUT);
    assert_eq!((r.access, r.csrf), (Access::Admin, Csrf::Always));
    // The media rows (ADR 0008) are the only ones whose `HEAD` is refused: live, its WebSocket,
    // clip and recap. The HTTP ones are viewer `GET`s that need the CSRF header of a cookie
    // caller; the WebSocket is an upgrade, so `Origin` (rule 2) and no CSRF header.
    let media: Vec<_> = ROUTES
        .iter()
        .filter(|r| r.head == Head::Reject)
        .map(|r| (r.method.as_str(), r.path, r.access, r.csrf))
        .collect();
    assert_eq!(
        media,
        [
            (
                "GET",
                "/api/v1/cameras/{id}/live",
                Access::Viewer,
                Csrf::Always
            ),
            (
                "GET",
                "/api/v1/cameras/{id}/live/ws",
                Access::Viewer,
                Csrf::OriginOnly
            ),
            (
                "GET",
                "/api/v1/cameras/{id}/clip",
                Access::Viewer,
                Csrf::Always
            ),
            (
                "GET",
                "/api/v1/cameras/{id}/recap",
                Access::Viewer,
                Csrf::Always
            ),
        ]
    );
    // Only the logout does not keep a session alive.
    let no_touch: Vec<_> = ROUTES
        .iter()
        .filter(|r| !r.touches)
        .map(|r| (r.method.as_str(), r.path))
        .collect();
    assert_eq!(no_touch, [("DELETE", "/api/v1/session")]);
}

/// ADR 0009 section 6: the recordings download is not a media route, so its `HEAD` is the verdict
/// of its `GET` row (the same row, with its CSRF rule), while the four media rows refuse `HEAD`
/// (#395).
#[test]
fn head_of_the_download_is_its_get_row_and_head_of_the_media_routes_is_refused() {
    let path = "/api/v1/recordings/{id}/file";
    let get = resolve(ROUTES, &Method::GET, path);
    assert!(matches!(get, Resolved::Row(r) if r.head == Head::Inherit && r.csrf == Csrf::Always));
    assert_eq!(resolve(ROUTES, &Method::HEAD, path), get);
    for media in [
        "/api/v1/cameras/{id}/live",
        "/api/v1/cameras/{id}/clip",
        "/api/v1/cameras/{id}/recap",
    ] {
        assert!(
            matches!(
                resolve(ROUTES, &Method::HEAD, media),
                Resolved::MethodNotAllowed { .. }
            ),
            "{media}"
        );
    }
}

/// The document says for each route what the table says about a password that must be changed and
/// about the fresh check, and has no route besides the table.
#[test]
fn the_document_says_what_the_table_refuses() {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/openapi.json");
    let text = std::fs::read_to_string(file).unwrap();
    let doc: serde_json::Value = serde_json::from_str(&text).unwrap();
    let paths = doc["paths"].as_object().unwrap();
    for r in ROUTES {
        let method = r.method.as_str().to_ascii_lowercase();
        let op = &paths[r.path][method.as_str()];
        assert!(op.is_object(), "{method} {} is not in the document", r.path);
        let refusal = op["responses"]["403"]["description"].as_str();
        let says = |code: &str| refusal.is_some_and(|text| text.contains(code));
        let closed = r.while_must_change == WhileMustChange::Closed;
        assert_eq!(
            says("password_change_required"),
            closed,
            "{method} {}",
            r.path
        );
        assert_eq!(says("fresh_check_required"), r.fresh, "{method} {}", r.path);
    }
    let documented: usize = paths.values().map(|p| p.as_object().unwrap().len()).sum();
    assert_eq!(documented, ROUTES.len());
}
