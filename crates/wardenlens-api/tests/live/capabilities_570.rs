//! `GET /api/v1/live/capabilities` (#570, ADR 0008 section 8), over the public API only: the
//! recommendation over class and HTTP version, the connection facts, the effective limits and the
//! fail-closed answers. Synthetic data only.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::http::{Method, StatusCode, Version, header};
use serde_json::{Value, json};
use tower::ServiceExt as _;
use wardenlens_api::{
    ClipSettings, ConnectionControl, ShutdownSignal, connection_control, with_clips,
};
use wardenlens_core::live::{
    ClassifierConfig, ClientClassifier, ClipLimits, IpNet, LiveLimits, LiveLimitsInput,
};
use wardenlens_core::time::{Clock, Timestamp};

use super::support::*;

const PATH: &str = "/api/v1/live/capabilities";
/// A private-network client: class `Local`, not loopback.
const LAN: &str = "192.168.1.5:50000";

struct Fixed;

impl Clock for Fixed {
    fn now(&self) -> Timestamp {
        Timestamp::from_unix_millis(1_700_000_000_000)
    }
}

fn clipped(rig: &Rig, clip: ClipLimits) -> Router {
    with_clips(rig.app.clone(), ClipSettings::new(clip, Arc::new(Fixed)))
}

/// One capabilities request: from `from`, over `version`, on `control` when there is one.
async fn ask(
    app: &Router,
    auth: &str,
    from: &str,
    version: Version,
    control: Option<&ConnectionControl>,
) -> (StatusCode, Value, axum::http::HeaderMap) {
    let mut req = request_from(Method::GET, PATH, Some(auth), from);
    *req.version_mut() = version;
    if let Some(c) = control {
        req.extensions_mut().insert(c.clone());
    }
    let resp = app.clone().oneshot(req).await.unwrap();
    let (status, headers) = (resp.status(), resp.headers().clone());
    let body = text(resp).await;
    let doc = serde_json::from_str(&body).unwrap_or(Value::Null);
    (status, doc, headers)
}

/// The ADR 0008 section 8 example document, for a client on the default limits.
fn adr_example(class: &str, version: &str, recommended: &str, transports: &Value) -> Value {
    json!({
        "client_class": class, "tls": false, "http_version": version,
        "transports": transports, "recommended": recommended,
        "streams": ["main", "sub"], "modes": ["all", "keyframes"],
        "limits": {
            "live_streams": 32, "live_streams_per_principal": 16,
            "media_streams_per_connection": 12, "live_streams_per_connection": 10,
            "remote_streams": 8, "remote_streams_per_principal": 4,
            "h2_max_concurrent_streams": 16, "live_window_bytes": 25_165_824_u64,
            "clip_max_span_secs": 300, "clip_max_bytes": 536_870_912_u64,
            "recap_max_secs": 30, "recap_window_secs": 600
        }
    })
}

/// The whole document for a local client on h2 is the ADR's example with `http` recommended: every
/// key of it, and no other.
#[tokio::test(start_paused = true)]
async fn the_default_document_is_the_adr_example() {
    let rig = rig_with(limits(|_| {}));
    let app = clipped(&rig, ClipLimits::default());
    let (status, doc, _) = ask(&app, &rig.auth[0], LAN, Version::HTTP_2, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        doc,
        adr_example("local", "h2", "http", &json!(["http", "ws"]))
    );
}

/// `recommended` over the class of the client and the HTTP version of the connection, loopback
/// included: `http` only for a local client on h2 (the ticket's table).
#[tokio::test(start_paused = true)]
async fn recommended_is_http_only_for_a_local_client_on_h2() {
    let rig = rig_with(limits(|_| {}));
    let app = clipped(&rig, ClipLimits::default());
    let table = [
        (LAN, Version::HTTP_2, "local", "h2", "http"),
        (LAN, Version::HTTP_11, "local", "http/1.1", "ws"),
        (LOCAL, Version::HTTP_2, "local", "h2", "http"),
        // Loopback on plain HTTP/1.1: ws (an h1 page would starve on its six connections).
        (LOCAL, Version::HTTP_11, "local", "http/1.1", "ws"),
        (REMOTE, Version::HTTP_2, "remote", "h2", "ws"),
        (REMOTE, Version::HTTP_11, "remote", "http/1.1", "ws"),
        // A version that is neither is the fail-safe, h1.
        (LAN, Version::HTTP_10, "local", "http/1.1", "ws"),
    ];
    for (from, version, class, http_version, want) in table {
        let (status, doc, _) = ask(&app, &rig.auth[0], from, version, None).await;
        assert_eq!(status, StatusCode::OK, "{from} {version:?}");
        assert_eq!(doc["client_class"], class, "{from} {version:?}");
        assert_eq!(doc["http_version"], http_version, "{from} {version:?}");
        assert_eq!(doc["recommended"], want, "{from} {version:?}");
    }
}

/// A remote client is told `ws` only: HTTP live answers it `403`, so it is not offered.
#[tokio::test(start_paused = true)]
async fn a_remote_client_is_offered_the_websocket_only() {
    let rig = rig_with(limits(|_| {}));
    let app = clipped(&rig, ClipLimits::default());
    let (_, doc, _) = ask(&app, &rig.auth[0], REMOTE, Version::HTTP_2, None).await;
    assert_eq!(doc["transports"], json!(["ws"]));
    let (_, doc, _) = ask(&app, &rig.auth[0], LAN, Version::HTTP_2, None).await;
    assert_eq!(doc["transports"], json!(["http", "ws"]));
}

/// The class comes from the one classifier: a forwarding header from an untrusted peer makes a
/// loopback request remote, and a trusted proxy's `X-Forwarded-For` decides it.
#[tokio::test(start_paused = true)]
async fn the_class_is_the_live_routes_classifier() {
    let trusting = ClientClassifier::new(ClassifierConfig {
        trusted_proxies: vec!["127.0.0.1/32".parse::<IpNet>().unwrap()],
        ..ClassifierConfig::default()
    });
    let plain = rig_with(limits(|_| {}));
    let trusted = rig_classified(
        limits(|_| {}),
        ShutdownSignal::never(),
        Duration::ZERO,
        1,
        Some(trusting),
    );
    for (rig, header_value, want) in [
        (&plain, "192.168.1.9", "remote"),
        (&trusted, "192.168.1.9", "local"),
        (&trusted, "203.0.113.9", "remote"),
    ] {
        let app = clipped(rig, ClipLimits::default());
        let mut req = request_from(Method::GET, PATH, Some(&rig.auth[0]), LOCAL);
        req.headers_mut()
            .insert("x-forwarded-for", header_value.parse().unwrap());
        let resp = app.oneshot(req).await.unwrap();
        let doc: Value = serde_json::from_str(&text(resp).await).unwrap();
        assert_eq!(doc["client_class"], want, "{header_value}");
    }
    // A request with no peer address at all is the fail-safe class.
    let app = clipped(&plain, ClipLimits::default());
    let req = {
        let mut r = axum::http::Request::builder()
            .uri(PATH)
            .header(header::AUTHORIZATION, &plain.auth[0])
            .body(axum::body::Body::empty())
            .unwrap();
        *r.version_mut() = Version::HTTP_2;
        r
    };
    let doc: Value = serde_json::from_str(&text(app.oneshot(req).await.unwrap()).await).unwrap();
    assert_eq!(doc["client_class"], "remote");
    assert_eq!(doc["recommended"], "ws");
}

/// `tls` is what the accept loop's handle says about this connection; no handle is plain.
#[tokio::test(start_paused = true)]
async fn tls_is_the_connections_own() {
    let rig = rig_with(limits(|_| {}));
    let app = clipped(&rig, ClipLimits::default());
    for (control, want) in [
        (None, false),
        (Some(connection_control(Duration::from_secs(1)).0), false),
        (
            Some(connection_control(Duration::from_secs(1)).0.with_tls(true)),
            true,
        ),
        (
            Some(
                connection_control(Duration::from_secs(1))
                    .0
                    .with_tls(true)
                    .with_tls(false),
            ),
            false,
        ),
    ] {
        let (_, doc, _) = ask(&app, &rig.auth[0], LAN, Version::HTTP_2, control.as_ref()).await;
        assert_eq!(doc["tls"], want);
    }
}

/// A non-default configuration is reported, not the defaults: every one of the twelve limits has a
/// distinct non-default value and is read back from the right key.
#[tokio::test(start_paused = true)]
async fn the_limits_are_the_configured_values() {
    let live = LiveLimits::new(LiveLimitsInput {
        max_streams: 20,
        max_streams_per_principal: 9,
        max_media_streams_per_connection: 8,
        max_live_streams_per_connection: Some(5),
        remote_streams: 6,
        remote_streams_per_principal: 3,
        window_bytes: 30 * 1024 * 1024,
        ..LiveLimitsInput::default()
    })
    .unwrap();
    let clip = ClipLimits::new(120, 64 * 1024 * 1024, 5000)
        .unwrap()
        .with_recap(45, 900)
        .unwrap();
    let rig = rig_with(live);
    let app = clipped(&rig, clip);
    let (status, doc, _) = ask(&app, &rig.auth[0], LAN, Version::HTTP_2, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        doc["limits"],
        json!({
            "live_streams": 20, "live_streams_per_principal": 9,
            "media_streams_per_connection": 8, "live_streams_per_connection": 5,
            "remote_streams": 6, "remote_streams_per_principal": 3,
            "h2_max_concurrent_streams": 16, "live_window_bytes": 31_457_280_u64,
            "clip_max_span_secs": 120, "clip_max_bytes": 67_108_864_u64,
            "recap_max_secs": 45, "recap_window_secs": 900
        })
    );
}

/// The default live sub-cap follows the budget (`min(10, budget - 2)`): the document reports the
/// derived value the routes enforce, not the key's default.
#[tokio::test(start_paused = true)]
async fn the_derived_live_sub_cap_is_reported() {
    let rig = rig_with(limits(|l| l.max_media_streams_per_connection = 6));
    let app = clipped(&rig, ClipLimits::default());
    let (_, doc, _) = ask(&app, &rig.auth[0], LAN, Version::HTTP_2, None).await;
    assert_eq!(doc["limits"]["live_streams_per_connection"], 4);
    assert_eq!(doc["limits"]["media_streams_per_connection"], 6);
}

/// With no live settings or no clip settings the effective limits are unknown: `503`, nothing
/// guessed.
#[tokio::test(start_paused = true)]
async fn missing_settings_fail_closed() {
    let rig = rig_with(limits(|_| {}));
    // Live settings, no clip settings.
    let (status, _, _) = ask(&rig.app, &rig.auth[0], LAN, Version::HTTP_2, None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    // Clip settings, no live settings.
    let registry_only = bare_router();
    let app = with_clips(
        registry_only.0,
        ClipSettings::new(ClipLimits::default(), Arc::new(Fixed)),
    );
    let (status, _, _) = ask(&app, &registry_only.1, LAN, Version::HTTP_2, None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

/// The route needs a credential, and a bearer needs no CSRF header.
#[tokio::test(start_paused = true)]
async fn authentication_is_required() {
    let rig = rig_with(limits(|_| {}));
    let app = clipped(&rig, ClipLimits::default());
    let resp = app
        .clone()
        .oneshot(request(Method::GET, PATH, None))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let resp = app
        .oneshot(request(Method::GET, PATH, Some("Bearer wl_nonsense")))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

/// The answer is about one connection and one peer: it is never cacheable.
#[tokio::test(start_paused = true)]
async fn the_answer_is_not_cacheable() {
    let rig = rig_with(limits(|_| {}));
    let app = clipped(&rig, ClipLimits::default());
    let (_, _, headers) = ask(&app, &rig.auth[0], LAN, Version::HTTP_2, None).await;
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(headers[header::CONTENT_TYPE], "application/json");
}

/// The document takes no stream slot of any kind: many requests on one connection leave its media
/// budget and the live caps untouched.
#[tokio::test(start_paused = true)]
async fn the_document_takes_no_stream_slot() {
    let rig = rig_with(limits(|l| {
        l.max_streams = 1;
        l.max_streams_per_principal = 1;
        l.remote_streams = 1;
        l.remote_streams_per_principal = 1;
        l.max_media_streams_per_connection = 3;
        l.max_live_streams_per_connection = Some(1);
    }));
    let app = clipped(&rig, ClipLimits::default());
    let (control, _end) = connection_control(Duration::from_secs(120));
    for _ in 0..20 {
        let (status, _, _) = ask(&app, &rig.auth[0], LAN, Version::HTTP_2, Some(&control)).await;
        assert_eq!(status, StatusCode::OK);
    }
    let live = rig.get_via(&control, 0, LIVE).await;
    assert_eq!(live.status(), StatusCode::OK);
}
