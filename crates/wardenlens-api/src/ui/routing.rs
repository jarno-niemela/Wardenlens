//! Path classification (ADR 0010 section 5), evaluated on the raw request path: never
//! decoded, never containing the query. A pass-list, not a shape heuristic (SEC-10): a path
//! is a UI route only when it matches one of the listed forms exactly.

/// The committed client-route roots (`ui-routes.txt`), one per line. The UI crate checks its
/// own section table against the same file.
pub(crate) const CLIENT_ROOTS_FILE: &str = include_str!("../../ui-routes.txt");

/// Longest accepted dynamic segment.
const MAX_SEGMENT: usize = 64;
/// Prefix of every asset path.
const ASSETS_PREFIX: &str = "/assets/";

/// What a non-`/api/` path names.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Route<'a> {
    /// `/` or a pass-listed client route: `index.html`.
    Index,
    /// `/assets/<name>`: a candidate manifest name (the bundle decides whether it exists).
    Asset(&'a str),
    /// Anything else.
    NotFound,
}

/// Classifies a raw request path.
pub(crate) fn route(path: &str) -> Route<'_> {
    if path == "/" {
        return Route::Index;
    }
    if let Some(name) = path.strip_prefix(ASSETS_PREFIX) {
        return Route::Asset(name);
    }
    if is_client_route(path) {
        Route::Index
    } else {
        Route::NotFound
    }
}

fn is_client_route(path: &str) -> bool {
    let Some(rest) = path.strip_prefix('/') else {
        return false;
    };
    let mut segments = rest.split('/');
    let Some(root) = segments.next() else {
        return false;
    };
    if !CLIENT_ROOTS_FILE.lines().any(|line| line == root) {
        return false;
    }
    let mut dynamic = 0_usize;
    for segment in segments {
        dynamic = dynamic.saturating_add(1);
        if dynamic > 2 || !is_dynamic_segment(segment) {
            return false;
        }
    }
    true
}

/// `^[A-Za-z0-9._~:+-]{1,64}$`, and not `.` or `..`.
fn is_dynamic_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment.len() <= MAX_SEGMENT
        && segment != "."
        && segment != ".."
        && segment.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b':' | b'+' | b'-')
        })
}
