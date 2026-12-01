//! #288: the header layer overrides whatever an inner handler set (ADR 0010 section 5).

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, header};
use axum::routing::get;
use tower::ServiceExt as _;

use crate::headers::{ALWAYS, CSP, HSTS};
use crate::{LIMITS, with_layers};

/// A handler that tries to weaken every header the layer owns.
async fn weak() -> (HeaderMap, &'static str) {
    let mut h = HeaderMap::new();
    for (name, _) in ALWAYS {
        h.insert(
            name,
            "weak"
                .parse()
                .unwrap_or_else(|_| header::HeaderValue::from_static("")),
        );
    }
    h.insert(
        "strict-transport-security",
        header::HeaderValue::from_static("max-age=0"),
    );
    h.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("public, max-age=999"),
    );
    (h, "x")
}

async fn send(path: &str, host: &str) -> HeaderMap {
    let app = with_layers(
        Router::new()
            .route("/api/x", get(weak))
            .route("/ui", get(weak)),
        LIMITS,
    );
    let req = Request::builder()
        .uri(path)
        .header(header::HOST, host)
        .body(Body::empty())
        .unwrap_or_default();
    match app.oneshot(req).await {
        Ok(r) => r.headers().clone(),
        Err(e) => match e {},
    }
}

#[tokio::test]
async fn handlers_cannot_weaken_the_header_set() {
    for path in ["/api/x", "/ui"] {
        let h = send(path, "nvr.example.invalid").await;
        for (name, value) in ALWAYS {
            let all: Vec<_> = h.get_all(name).iter().collect();
            assert_eq!(all.len(), 1, "{path} {name}");
            assert_eq!(all[0], value, "{path} {name}");
        }
        assert_eq!(
            h.get("content-security-policy")
                .map(header::HeaderValue::as_bytes),
            Some(CSP.as_bytes())
        );
        assert_eq!(
            h.get("strict-transport-security")
                .map(header::HeaderValue::as_bytes),
            Some(HSTS.as_bytes())
        );
        let cache = h.get(header::CACHE_CONTROL).map(|v| v.as_bytes().to_vec());
        if path.starts_with("/api/") {
            assert_eq!(
                cache.as_deref(),
                Some(&b"no-store"[..]),
                "api responses are never cached"
            );
        } else {
            // The UI's own Cache-Control is not touched by the layer.
            assert_eq!(cache.as_deref(), Some(&b"public, max-age=999"[..]));
        }
    }
}

#[tokio::test]
async fn a_handler_cannot_send_hsts_to_a_local_host() {
    for host in ["localhost:8080", "127.0.0.1", "[::1]:1"] {
        let h = send("/ui", host).await;
        assert!(h.get("strict-transport-security").is_none(), "{host}");
        assert!(h.get("content-security-policy").is_some(), "{host}");
    }
}
