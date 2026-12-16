//! Adversary round 1 for #570: `GET /api/v1/live/capabilities` against the routes it describes.
//! Synthetic data only.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, Version, header};
use serde_json::Value;
use tower::ServiceExt as _;
use wardenlens_api::{ClipSettings, ShutdownSignal, with_clips};
use wardenlens_core::live::{ClassifierConfig, ClientClassifier, ClipLimits, IpNet};
use wardenlens_core::time::{Clock, Timestamp};

use super::support::*;

const PATH: &str = "/api/v1/live/capabilities";
const MIB: u64 = 1024 * 1024;

struct Fixed;

impl Clock for Fixed {
    fn now(&self) -> Timestamp {
        Timestamp::from_unix_millis(1_700_000_000_000)
    }
}

fn clipped(rig: &Rig, clip: ClipLimits) -> Router {
    with_clips(rig.app.clone(), ClipSettings::new(clip, Arc::new(Fixed)))
}

fn raw(
    method: Method,
    uri: &str,
    auth: &str,
    from: &str,
    version: Version,
    headers: &[(&str, &[u8])],
) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .version(version)
        .header(header::AUTHORIZATION, auth);
    for (name, value) in headers {
        b = b.header(*name, *value);
    }
    let mut req = b.body(Body::empty()).unwrap();
    let addr: std::net::SocketAddr = from.parse().unwrap();
    req.extensions_mut().insert(ConnectInfo(addr));
    req
}

/// The recap route cuts a recap at `min(recap.max_secs, clip.max_span_secs)` (`clips.rs`), and both
/// ranges overlap (`recap.max_secs` 5-120, `clip.max_span_secs` 10-900), so a valid configuration can
/// have `recap.max_secs` above the clip span. ADR 0008 section 8 says `limits` are the *effective*
/// values: the document must not promise a longer recap than the route will serve.
#[tokio::test(start_paused = true)]
async fn the_reported_recap_cap_is_the_one_a_recap_enforces() {
    let rig = rig_with(limits(|_| {}));
    let clip = ClipLimits::new(10, 16 * MIB, 1000)
        .unwrap()
        .with_recap(120, 600)
        .unwrap();
    let app = clipped(&rig, clip);
    let req = raw(
        Method::GET,
        PATH,
        &rig.auth[0],
        "192.168.1.5:5",
        Version::HTTP_2,
        &[],
    );
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let doc: Value = serde_json::from_str(&text(resp).await).unwrap();
    assert_eq!(
        doc["limits"]["recap_max_secs"], 10,
        "a recap is never longer than clip.max_span_secs: {doc}"
    );
}

const PEERS: [&str; 8] = [
    "127.0.0.1:5",
    "192.168.1.5:5",
    "203.0.113.9:5",
    "[::1]:5",
    "[::ffff:192.168.1.5]:5",
    "[::ffff:203.0.113.9]:5",
    "[fe80::1]:5",
    "[fd00::1]:5",
];
type Lines = &'static [(&'static str, &'static [u8])];

const HEADER_SETS: &[Lines] = &[
    &[],
    &[("x-forwarded-for", b"192.168.1.9")],
    &[("x-forwarded-for", b"203.0.113.7")],
    &[("x-forwarded-for", b"203.0.113.7, 192.168.1.9")],
    &[("x-forwarded-for", b"192.168.1.9, 127.0.0.1")],
    &[("x-forwarded-for", b"nonsense")],
    &[("x-forwarded-for", b"\xff\xfe")],
    &[("x-forwarded-for", b"::ffff:192.168.1.9")],
    &[
        ("x-forwarded-for", b"192.168.1.9"),
        ("x-forwarded-for", b"203.0.113.7"),
    ],
    &[("forwarded", b"for=192.168.1.9")],
    &[("x-real-ip", b"192.168.1.9")],
    &[
        ("x-forwarded-for", b"192.168.1.9"),
        ("forwarded", b"for=192.168.1.9"),
    ],
    &[("x-forwarded-for", b"")],
];

/// The oracle: `transports` offers `http` exactly when the HTTP live route does not refuse the
/// class (`403 transport_not_allowed`), for the same peer and the same forwarding headers, with and
/// without a trusted proxy. Any drift between the document and the route shows here.
#[tokio::test(start_paused = true)]
async fn http_is_offered_exactly_when_the_live_route_admits_the_class() {
    let trusting = ClientClassifier::new(ClassifierConfig {
        trusted_proxies: vec![
            "127.0.0.1/32".parse::<IpNet>().unwrap(),
            "::1/128".parse::<IpNet>().unwrap(),
        ],
        ..ClassifierConfig::default()
    });
    let big = || limits(|_| {});
    let plain = rig_with(big());
    let trusted = rig_classified(
        big(),
        ShutdownSignal::never(),
        Duration::ZERO,
        1,
        Some(trusting),
    );
    for rig in [&plain, &trusted] {
        let app = clipped(rig, ClipLimits::default());
        for from in PEERS {
            for headers in HEADER_SETS {
                let caps = app
                    .clone()
                    .oneshot(raw(
                        Method::GET,
                        PATH,
                        &rig.auth[0],
                        from,
                        Version::HTTP_2,
                        headers,
                    ))
                    .await
                    .unwrap();
                assert_eq!(caps.status(), StatusCode::OK, "{from} {headers:?}");
                let doc: Value = serde_json::from_str(&text(caps).await).unwrap();
                let offers_http = doc["transports"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|t| t == "http");
                let live = app
                    .clone()
                    .oneshot(raw(
                        Method::GET,
                        LIVE,
                        &rig.auth[0],
                        from,
                        Version::HTTP_2,
                        headers,
                    ))
                    .await
                    .unwrap();
                let status = live.status();
                let refused = if status == StatusCode::FORBIDDEN {
                    text(live).await.contains("transport_not_allowed")
                } else {
                    drop(live);
                    false
                };
                assert_eq!(
                    offers_http, !refused,
                    "{from} {headers:?}: document {doc}, live {status}"
                );
                assert_eq!(
                    doc["client_class"] == "local",
                    offers_http,
                    "{from} {headers:?}: {doc}"
                );
                let want = if offers_http { "http" } else { "ws" };
                assert_eq!(doc["recommended"], want, "{from} {headers:?}: {doc}");
            }
        }
    }
}

/// The `503` of a router without clip settings carries the error body the `OpenAPI` document declares
/// for it (`ErrorBody`), not an empty body.
#[tokio::test(start_paused = true)]
async fn a_503_carries_the_declared_error_body() {
    let rig = rig_with(limits(|_| {}));
    let resp = rig
        .app
        .clone()
        .oneshot(raw(
            Method::GET,
            PATH,
            &rig.auth[0],
            "192.168.1.5:5",
            Version::HTTP_11,
            &[],
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = serde_json::from_str(&text(resp).await).unwrap();
    assert!(body["error"].is_string(), "{body}");
}

/// A bearer `HEAD` is the `GET` without a body; any other method is `405`; a query is ignored.
#[tokio::test(start_paused = true)]
async fn methods_and_queries() {
    let rig = rig_with(limits(|_| {}));
    let app = clipped(&rig, ClipLimits::default());
    let head = app
        .clone()
        .oneshot(raw(
            Method::HEAD,
            PATH,
            &rig.auth[0],
            "192.168.1.5:5",
            Version::HTTP_11,
            &[],
        ))
        .await
        .unwrap();
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(text(head).await, "");
    for method in [Method::POST, Method::PUT, Method::DELETE, Method::PATCH] {
        let resp = app
            .clone()
            .oneshot(raw(
                method.clone(),
                PATH,
                &rig.auth[0],
                "192.168.1.5:5",
                Version::HTTP_11,
                &[],
            ))
            .await
            .unwrap();
        assert!(
            resp.status() == StatusCode::METHOD_NOT_ALLOWED
                || resp.status() == StatusCode::FORBIDDEN,
            "{method} {}",
            resp.status()
        );
    }
    let q = app
        .oneshot(raw(
            Method::GET,
            "/api/v1/live/capabilities?recommended=http&x=%00",
            &rig.auth[0],
            "203.0.113.9:5",
            Version::HTTP_2,
            &[],
        ))
        .await
        .unwrap();
    assert_eq!(q.status(), StatusCode::OK);
    let doc: Value = serde_json::from_str(&text(q).await).unwrap();
    assert_eq!(doc["recommended"], "ws");
}

/// The served `OpenAPI` document declares exactly the keys the route answers with, every one of them
/// required, at both levels.
#[tokio::test(start_paused = true)]
async fn the_openapi_schema_matches_the_document() {
    let rig = rig_with(limits(|_| {}));
    let app = clipped(&rig, ClipLimits::default());
    let doc: Value = {
        let resp = app
            .clone()
            .oneshot(raw(
                Method::GET,
                PATH,
                &rig.auth[0],
                "192.168.1.5:5",
                Version::HTTP_2,
                &[],
            ))
            .await
            .unwrap();
        serde_json::from_str(&text(resp).await).unwrap()
    };
    let spec: Value = {
        let resp = app
            .oneshot(raw(
                Method::GET,
                "/api/v1/openapi.json",
                &rig.auth[0],
                "192.168.1.5:5",
                Version::HTTP_11,
                &[],
            ))
            .await
            .unwrap();
        serde_json::from_str(&text(resp).await).unwrap()
    };
    let schemas = &spec["components"]["schemas"];
    for (name, value) in [
        ("LiveCapabilities", &doc),
        ("LiveCapabilityLimits", &doc["limits"]),
    ] {
        let mut answered: Vec<&String> = value.as_object().unwrap().keys().collect();
        answered.sort();
        let mut declared: Vec<&String> = schemas[name]["properties"]
            .as_object()
            .unwrap()
            .keys()
            .collect();
        declared.sort();
        let mut required: Vec<&str> = schemas[name]["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        required.sort_unstable();
        assert_eq!(answered, declared, "{name}");
        assert_eq!(
            answered.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
            required,
            "{name}"
        );
    }
    assert_eq!(
        spec["paths"][PATH]["get"]["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/LiveCapabilities"
    );
}
