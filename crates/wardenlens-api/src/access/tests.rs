//! The route table and its lookup (ADR 0009 section 6.2). Expected values are literal.

use axum::http::Method;
use wardenlens_core::user::Role;

use super::{Access, Csrf, Head, ROUTES, Resolved, Row, is_unsafe, path_matches, permits, resolve};

fn row(method: Method, path: &'static str, head: Head) -> Row {
    Row {
        method,
        path,
        access: Access::Viewer,
        csrf: Csrf::Never,
        head,
    }
}

#[test]
fn path_matching_table() {
    let cases: &[(&str, &str, bool)] = &[
        ("/api/v1/cameras", "/api/v1/cameras", true),
        ("/api/v1/cameras", "/api/v1/cameras/", false),
        ("/api/v1/cameras", "/api/v1/camera", false),
        ("/api/v1/cameras", "/api/v1/Cameras", false),
        ("/api/v1/cameras", "//api/v1/cameras", false),
        ("/api/v1/cameras/{id}", "/api/v1/cameras/a", true),
        ("/api/v1/cameras/{id}", "/api/v1/cameras/", false),
        ("/api/v1/cameras/{id}", "/api/v1/cameras/a/b", false),
        ("/api/v1/cameras/{id}", "/api/v1/cameras", false),
        ("/api/v1/cameras/{id}", "/api/v1/cameras/a%2Fb", true),
        (
            "/api/v1/recordings/{id}/file",
            "/api/v1/recordings/x/file",
            true,
        ),
        (
            "/api/v1/recordings/{id}/file",
            "/api/v1/recordings//file",
            false,
        ),
        (
            "/api/v1/recordings/{id}/file",
            "/api/v1/recordings/x/file/",
            false,
        ),
        (
            "/api/v1/recordings/{id}/file",
            "/api/v1/recordings/x/files",
            false,
        ),
    ];
    for (pattern, path, expected) in cases {
        assert_eq!(
            path_matches(pattern, path),
            *expected,
            "{pattern} vs {path}"
        );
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
    assert_eq!(get(Method::HEAD, "/p/x"), Resolved::Row(&table[3]));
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
        get(Method::OPTIONS, "/p/x"),
        Resolved::MethodNotAllowed {
            allow: "GET, HEAD".into(),
            public: false,
        }
    );
    assert_eq!(get(Method::GET, "/nope"), Resolved::NotFound);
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
    assert_eq!(get(Method::GET, "/a/"), Resolved::NotFound);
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

#[test]
fn no_two_rows_share_a_method_and_path_and_no_two_patterns_overlap() {
    for (i, a) in ROUTES.iter().enumerate() {
        for b in ROUTES.iter().skip(i + 1) {
            assert!(
                !(a.method == b.method && a.path == b.path),
                "duplicate {} {}",
                a.method,
                a.path
            );
            if a.path != b.path {
                // Two different patterns that can match one path would make the router and the
                // table pick differently.
                let overlap = a.path.split('/').count() == b.path.split('/').count()
                    && a.path
                        .split('/')
                        .zip(b.path.split('/'))
                        .all(|(x, y)| x == y || x.starts_with('{') || y.starts_with('{'));
                assert!(!overlap, "{} overlaps {}", a.path, b.path);
            }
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
    assert!(ROUTES.iter().all(|r| r.head == Head::Inherit));
}
