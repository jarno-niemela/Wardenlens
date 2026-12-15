//! `GET /api/v1/live/capabilities` behind the cookie rules (#570, ADR 0008 section 6 rule 1): a
//! session caller without the CSRF header is refused by the layer before the handler, and with it
//! the document answers.

use super::*;
use crate::access::ROUTES;
use crate::{ClipSettings, LiveSettings, ShutdownSignal, with_clips, with_live};
use wardenlens_core::live::{ClipLimits, LiveLimits, LiveLimitsInput};

const PATH: &str = "/api/v1/live/capabilities";

fn app(h: &Harness) -> Router {
    let live = LiveSettings::new(
        crate::tests::live::Fake::default(),
        LiveLimits::new(LiveLimitsInput::default()).unwrap(),
        ShutdownSignal::never(),
    );
    let clips = ClipSettings::new(ClipLimits::default(), h.clock.clone());
    with_clips(
        with_live(
            crate::tests::router_with_extra(crate::Extra {
                limits: crate::LIMITS,
                ui: None,
                sessions: Some(routes_shared(h.svc.clone())),
                table: ROUTES,
            }),
            live,
        ),
        clips,
    )
}

#[tokio::test]
async fn a_cookie_caller_without_the_csrf_header_is_403() {
    let h = harness();
    let app = app(&h);
    let alice = log_in(&h, "alice").await;
    let resp = app
        .clone()
        .oneshot(with_session(req(Method::GET, PATH), &alice).build())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(body_of(resp).await, r#"{"error":"csrf_failed"}"#);
}

#[tokio::test]
async fn a_cookie_caller_with_the_csrf_header_gets_the_document() {
    let h = harness();
    let app = app(&h);
    let alice = log_in(&h, "alice").await;
    let resp = app
        .clone()
        .oneshot(
            with_session(req(Method::GET, PATH), &alice)
                .h("x-wardenlens-csrf", alice.csrf.clone())
                .build(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let doc: Value = serde_json::from_str(&body_of(resp).await).unwrap();
    // The harness peer is a documentation address (not private, so remote), over HTTP/1.1 and no
    // accept loop (so plain).
    assert_eq!(doc["client_class"], "remote");
    assert_eq!(doc["transports"], serde_json::json!(["ws"]));
    assert_eq!(doc["http_version"], "http/1.1");
    assert_eq!(doc["recommended"], "ws");
    assert_eq!(doc["tls"], false);
}

/// A wrong token is as good as none.
#[tokio::test]
async fn a_cookie_caller_with_a_wrong_csrf_header_is_403() {
    let h = harness();
    let app = app(&h);
    let alice = log_in(&h, "alice").await;
    let resp = app
        .clone()
        .oneshot(
            with_session(req(Method::GET, PATH), &alice)
                .h("x-wardenlens-csrf", "A".repeat(43))
                .build(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

/// No credential at all is `401`.
#[tokio::test]
async fn no_credential_is_401() {
    let h = harness();
    let resp = app(&h)
        .oneshot(req(Method::GET, PATH).build())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}
