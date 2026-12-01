//! Response headers applied to every response of the router (ADR 0010 section 5).
//!
//! One outermost middleware with *overriding* semantics, so no handler or inner layer can
//! weaken them. Responses hyper writes before the router sees a request (a malformed
//! request) are outside this layer: a stated boundary.

use std::net::IpAddr;

use axum::extract::Request;
use axum::http::header::{CACHE_CONTROL, HOST};
use axum::http::{HeaderName, HeaderValue};
use axum::middleware::Next;
use axum::response::Response;

/// The Content Security Policy of ADR 0010 section 5, verbatim.
pub(crate) const CSP: &str = "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; img-src 'self' blob: data:; media-src blob:; connect-src 'self'; font-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";
/// HSTS value. The default of ADR 0009 section 8.7; `api.hsts_max_age_secs` and the
/// `secure_origin` condition arrive with the config task (#287).
pub(crate) const HSTS: &str = "max-age=86400";

/// Headers sent on every response.
pub(crate) const ALWAYS: [(&str, &str); 5] = [
    ("content-security-policy", CSP),
    ("x-content-type-options", "nosniff"),
    ("referrer-policy", "no-referrer"),
    ("cross-origin-opener-policy", "same-origin"),
    ("cross-origin-resource-policy", "same-origin"),
];

/// Applies the header set to the response of `next`.
pub(crate) async fn security_headers(req: Request, next: Next) -> Response {
    let api = is_api_path(req.uri().path());
    let send_hsts = !is_local_host(request_host(&req).as_deref());
    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();
    for (name, value) in ALWAYS {
        headers.insert(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
    if send_hsts {
        headers.insert(
            HeaderName::from_static("strict-transport-security"),
            HeaderValue::from_static(HSTS),
        );
    } else {
        headers.remove("strict-transport-security");
    }
    if api {
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    resp
}

/// Whether `path` belongs to the authenticated API: the exact, case-sensitive prefix `/api/`.
/// The one predicate for the dispatcher and the `/api/` cache header.
pub(crate) fn is_api_path(path: &str) -> bool {
    path.starts_with("/api/")
}

/// The request's host. An absolute-form request target (an authority in the URI, which is
/// what HTTP/2 `:authority` becomes) wins and `Host` is ignored (RFC 9112 section 3.2.2);
/// otherwise the `Host` header.
fn request_host(req: &Request) -> Option<String> {
    if let Some(authority) = req.uri().authority() {
        return Some(authority.as_str().to_owned());
    }
    req.headers()
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

/// Whether `host` (with an optional port) is a local one: after ASCII lowercasing and
/// stripping any port and one trailing dot, `localhost`, a `*.localhost` name or a loopback
/// literal. An absent host is not local (the header is harmless there).
pub(crate) fn is_local_host(host: Option<&str>) -> bool {
    let Some(host) = host else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    let name = if let Some(rest) = host.strip_prefix('[') {
        rest.split_once(']').map_or(rest, |(h, _)| h)
    } else if host.matches(':').count() == 1 {
        host.split_once(':').map_or(host.as_str(), |(h, _)| h)
    } else {
        host.as_str()
    };
    let name = name.strip_suffix('.').unwrap_or(name);
    if name == "localhost" || name.ends_with(".localhost") {
        return true;
    }
    name.parse::<IpAddr>().is_ok_and(|ip| match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v| v.is_loopback()),
    })
}

#[cfg(test)]
mod tests {
    use super::is_local_host;

    #[test]
    fn local_host_table() {
        let local = [
            "localhost",
            "LOCALHOST",
            "localhost:8080",
            "localhost.",
            "localhost.:8080",
            "a.localhost",
            "a.b.localhost:1",
            "127.0.0.1",
            "127.0.0.1:8080",
            "127.9.9.9",
            "[::1]",
            "[::1]:8080",
            "[::ffff:127.0.0.1]",
            "[::ffff:127.0.0.1]:9",
        ];
        let remote = [
            "example.invalid",
            "example.invalid:8080",
            "notlocalhost",
            "localhost.example.invalid",
            "localhostx",
            "192.0.2.1",
            "[2001:db8::1]",
            "[2001:db8::1]:443",
            "128.0.0.1",
            "",
        ];
        for h in local {
            assert!(is_local_host(Some(h)), "{h:?} is local");
        }
        for h in remote {
            assert!(!is_local_host(Some(h)), "{h:?} is not local");
        }
        assert!(!is_local_host(None));
    }
}
