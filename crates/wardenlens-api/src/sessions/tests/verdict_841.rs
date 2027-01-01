//! `POST /api/v1/events/{id}/verdict` by a browser session (#841): an admin with `Origin` and the CSRF header, and nobody else.

use super::*;
use crate::access::ROUTES;
use crate::event_verdict::tests::{FakeReview, real_event};
use crate::tests::events_fake::FakeEvents;
use crate::{EventSettings, with_events};
use wardenlens_core::user::PrincipalKey;

const PATH: &str = "/api/v1/events/7/verdict";

fn app(h: &Harness, review: &FakeReview) -> Router {
    let router = crate::tests::router_with_extra(crate::Extra {
        limits: crate::LIMITS,
        ui: None,
        sessions: Some(routes_shared(h.svc.clone())),
        table: ROUTES,
    });
    with_events(
        router,
        EventSettings::new(FakeEvents::new()).with_review(review.clone()),
    )
}

#[tokio::test]
async fn a_session_needs_the_role_the_origin_and_the_csrf_header() {
    let h = harness();
    let review = FakeReview::new(Ok(real_event()));
    let app = app(&h, &review);
    let (admin, viewer) = (log_in(&h, "root").await, log_in(&h, "alice").await);
    let click = || req(Method::POST, PATH).json(r#"{"verdict":"real"}"#);
    let csrf = |r: Req, l: &Login| r.h("x-wardenlens-csrf", l.csrf.clone());
    let refused = [
        ("a viewer", unsafe_headers(click(), &viewer), "forbidden"),
        (
            "no CSRF header",
            with_session(click(), &admin).h("origin", ORIGIN_OK),
            "csrf_failed",
        ),
        (
            "the token of another session",
            csrf(
                with_session(click(), &admin).h("origin", ORIGIN_OK),
                &viewer,
            ),
            "csrf_failed",
        ),
        (
            "no Origin",
            csrf(with_session(click(), &admin), &admin),
            "origin_not_allowed",
        ),
        (
            "another Origin",
            csrf(
                with_session(click(), &admin).h("origin", "https://evil.example"),
                &admin,
            ),
            "origin_not_allowed",
        ),
    ];
    for (what, request, code) in refused {
        let response = app.clone().oneshot(request.build()).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{what}");
        assert_eq!(json_of(response).await["error"], code, "{what}");
    }
    let nobody = app
        .clone()
        .oneshot(click().h("origin", ORIGIN_OK).build())
        .await
        .unwrap();
    assert_eq!(nobody.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(review.asked(), [0; 0]);

    let response = app
        .clone()
        .oneshot(unsafe_headers(click(), &admin).build())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(review.asked(), [7]);
    let by = review.by();
    assert!(
        matches!(by.as_slice(), [PrincipalKey::User(id)] if id.get() == 2),
        "{by:?}"
    );
}
