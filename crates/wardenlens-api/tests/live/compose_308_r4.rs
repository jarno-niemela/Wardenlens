//! Adversary, #308 r4: the clip and recap routes composed with #500's live route on one router
//! (`with_live` then `with_clips`), and on one connection. Synthetic data only; paused tokio time.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::http::{Method, StatusCode, header};
use tower::ServiceExt as _;
use wardenlens_api::{
    ClipSettings, ConnectionControl, ShutdownSignal, connection_control, with_clips,
};
use wardenlens_core::live::ClipLimits;
use wardenlens_core::time::{Clock, Timestamp};

use super::support::*;

/// A fixed wall clock: 2023-11-14T22:13:20Z.
struct Fixed;

impl Clock for Fixed {
    fn now(&self) -> Timestamp {
        Timestamp::from_unix_millis(1_700_000_000_000)
    }
}

/// A clip range inside the clamp and the span cap; the index lists nothing, so `404`.
const CLIP: &str = "/api/v1/cameras/cam-a/clip?from=2023-11-14T22:10:00Z&to=2023-11-14T22:11:00Z";
const RECAP: &str = "/api/v1/cameras/cam-a/recap";

fn clipped(rig: &Rig) -> Router {
    with_clips(
        rig.app.clone(),
        ClipSettings::new(ClipLimits::default(), Arc::new(Fixed)),
    )
}

fn budget(budget: u32, sub_cap: u32) -> wardenlens_core::live::LiveLimits {
    limits(|l| {
        l.max_media_streams_per_connection = budget;
        l.max_live_streams_per_connection = Some(sub_cap);
        l.max_streams = 64;
        l.max_streams_per_principal = 32;
    })
}

async fn send(
    app: &Router,
    control: Option<&ConnectionControl>,
    method: Method,
    uri: &str,
    auth: &str,
    from: &str,
) -> axum::http::Response<axum::body::Body> {
    let mut req = request_from(method, uri, Some(auth), from);
    if let Some(c) = control {
        req.extensions_mut().insert(c.clone());
    }
    app.clone().oneshot(req).await.unwrap()
}

/// Both settings survive each other's layer: the clip answers from its handler (`404`, not the
/// fail-closed `503`) and the live route still streams.
#[tokio::test(start_paused = true)]
async fn clip_and_live_both_find_their_settings_on_one_router() {
    let rig = rig_with(budget(12, 10));
    let app = clipped(&rig);
    let resp = send(&app, None, Method::GET, CLIP, &rig.auth[0], LOCAL).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{}", text(resp).await);
    let resp = send(&app, None, Method::GET, LIVE, &rig.auth[0], LOCAL).await;
    assert_eq!(resp.status(), StatusCode::OK);
}

/// `HEAD` on every media route is `405` with `Allow: GET` under both layers, and takes nothing.
#[tokio::test(start_paused = true)]
async fn head_on_every_media_route_is_405_under_live_and_clips() {
    let rig = rig_with(budget(12, 10));
    let app = clipped(&rig);
    for uri in [LIVE, CLIP, RECAP] {
        let resp = send(&app, None, Method::HEAD, uri, &rig.auth[0], LOCAL).await;
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED, "{uri}");
        let allow = resp.headers().get(header::ALLOW).unwrap().to_str().unwrap();
        assert!(!allow.contains("HEAD"), "{uri}: {allow}");
        assert!(allow.contains("GET"), "{uri}: {allow}");
    }
    assert_eq!(rig.hub.calls(), 0);
}

/// The live client class (`403 transport_not_allowed` for `Remote`) belongs to HTTP live only: a
/// remote client's clip and recap are not refused by it.
#[tokio::test(start_paused = true)]
async fn a_remote_client_clip_is_not_refused_by_the_live_transport_class() {
    let rig = rig_with(budget(12, 10));
    let app = clipped(&rig);
    let resp = send(&app, None, Method::GET, LIVE, &rig.auth[0], REMOTE).await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "the class is in force"
    );
    let resp = send(&app, None, Method::GET, CLIP, &rig.auth[0], REMOTE).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{}", text(resp).await);
    // No events port: the recap is the fail-closed 503, not a 403.
    let resp = send(&app, None, Method::GET, RECAP, &rig.auth[0], REMOTE).await;
    let status = resp.status();
    let body = text(resp).await;
    assert_ne!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(!body.contains("transport_not_allowed"), "{body}");
}

/// A connection holding its whole live sub-cap still gets clips (they are not live), and a clip
/// on it neither takes a live slot nor is answered `use_ws`.
#[tokio::test(start_paused = true)]
async fn a_full_live_sub_cap_does_not_refuse_a_clip_on_the_same_connection() {
    for &(b, sub) in &[(12u32, 10u32), (3, 1), (5, 3)] {
        let rig = rig_full(budget(b, sub), ShutdownSignal::never(), Duration::ZERO, 1);
        let app = clipped(&rig);
        let (control, _end) = connection_control(Duration::from_secs(120));
        let mut bodies = Vec::new();
        for _ in 0..sub {
            let resp = send(&app, Some(&control), Method::GET, LIVE, &rig.auth[0], LOCAL).await;
            assert_eq!(resp.status(), StatusCode::OK);
            bodies.push(resp.into_body());
        }
        let resp = send(&app, Some(&control), Method::GET, LIVE, &rig.auth[0], LOCAL).await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(text(resp).await.contains("use_ws"));
        for _ in 0..(b + 2) {
            let resp = send(&app, Some(&control), Method::GET, CLIP, &rig.auth[0], LOCAL).await;
            let status = resp.status();
            let body = text(resp).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "({b},{sub}): {body}");
        }
        // The clips took no live slot: dropping one live body frees exactly one.
        bodies.pop();
        settle().await;
        let resp = send(&app, Some(&control), Method::GET, LIVE, &rig.auth[0], LOCAL).await;
        assert_eq!(resp.status(), StatusCode::OK, "({b},{sub})");
        let resp = send(&app, Some(&control), Method::GET, LIVE, &rig.auth[0], LOCAL).await;
        assert_eq!(
            resp.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "({b},{sub})"
        );
    }
}

/// The live global cap and the download cap the clip shares are different counters: every live
/// stream of the service open (and the principal at its live share) leaves clips alone.
#[tokio::test(start_paused = true)]
async fn the_live_global_and_principal_caps_do_not_refuse_clips() {
    let rig = rig_full(
        limits(|l| {
            l.max_streams = 2;
            l.remote_streams = 2;
            l.max_streams_per_principal = 1;
            l.remote_streams_per_principal = 1;
        }),
        ShutdownSignal::never(),
        Duration::ZERO,
        2,
    );
    let app = clipped(&rig);
    let a = send(&app, None, Method::GET, LIVE, &rig.auth[0], LOCAL).await;
    let b = send(&app, None, Method::GET, LIVE, &rig.auth[1], LOCAL).await;
    assert_eq!(a.status(), StatusCode::OK);
    assert_eq!(b.status(), StatusCode::OK);
    let c = send(&app, None, Method::GET, LIVE, &rig.auth[0], LOCAL).await;
    assert_eq!(c.status(), StatusCode::TOO_MANY_REQUESTS);
    // Above the download cap (8) as well: each clip releases its permit when it answers.
    for who in [0usize, 1] {
        for _ in 0..10 {
            let resp = send(&app, None, Method::GET, CLIP, &rig.auth[who], LOCAL).await;
            assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        }
    }
    drop((a, b));
}
