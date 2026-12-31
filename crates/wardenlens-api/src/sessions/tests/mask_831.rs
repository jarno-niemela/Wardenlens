//! The motion mask by a browser session (#831): any user reads it, and only an admin with `Origin` and the CSRF header changes
//! it.

use super::*;
use crate::access::ROUTES;
use crate::motion_mask::tests::{FakeMasks, OK_BODY, view};
use crate::with_motion_masks;

const PATH: &str = "/api/v1/cameras/cam-a/motion-mask";

#[tokio::test]
async fn a_session_needs_the_role_the_origin_and_the_csrf_header_for_the_write_only() {
    let h = harness();
    let masks = FakeMasks::new(Ok(view()));
    let router = crate::tests::router_with_extra(crate::Extra {
        limits: crate::LIMITS,
        ui: None,
        sessions: Some(routes_shared(h.svc.clone())),
        table: ROUTES,
    });
    let app = with_motion_masks(router, masks.clone());
    let (admin, viewer) = (log_in(&h, "root").await, log_in(&h, "alice").await);
    let put = || req(Method::PUT, PATH).json(OK_BODY);
    let csrf = |r: Req, l: &Login| r.h("x-wardenlens-csrf", l.csrf.clone());
    let by_admin = |origin| with_session(put(), &admin).h("origin", origin);
    let refused = [
        ("a viewer", unsafe_headers(put(), &viewer), "forbidden"),
        ("no CSRF header", by_admin(ORIGIN_OK), "csrf_failed"),
        (
            "the CSRF token of another session",
            csrf(by_admin(ORIGIN_OK), &viewer),
            "csrf_failed",
        ),
        (
            "no Origin",
            csrf(with_session(put(), &admin), &admin),
            "origin_not_allowed",
        ),
        (
            "another Origin",
            csrf(by_admin("https://evil.example"), &admin),
            "origin_not_allowed",
        ),
    ];
    for (what, request, code) in refused {
        let response = app.clone().oneshot(request.build()).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{what}");
        assert_eq!(json_of(response).await["error"], code, "{what}");
    }
    assert_eq!(masks.edits(), []);

    let good = unsafe_headers(put(), &admin).build();
    let response = app.clone().oneshot(good).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let by = masks.edits().remove(0).1.by;
    let id = by.strip_prefix("user ").unwrap();
    assert!(id.parse::<i64>().is_ok(), "an id and no name: {by}");

    let read = with_session(req(Method::GET, PATH), &viewer).build();
    let response = app.oneshot(read).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}
