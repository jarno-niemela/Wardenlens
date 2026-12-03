//! Round-2 adversary (#293): a method the router serves on a listed path, without a row of its
//! own. Rewritten to the controller's ruling (round 3): the table lists other methods for the
//! path, so the answer is `405` with the table's `Allow` and the handler is never reached; `403`
//! is for a matched path with no row at all (ADR 0009 section 6.1 step 3, section 6.3).

use std::sync::atomic::AtomicUsize;

use super::*;

#[tokio::test]
async fn a_served_method_without_a_row_on_a_listed_path_is_405_and_never_reaches_the_handler() {
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    async fn ok() -> &'static str {
        CALLS.fetch_add(1, Ordering::SeqCst);
        "ok"
    }
    let h = harness();
    let (_, auth) = crate::sessions::routes_parts(h.svc.clone());
    // The table lists only `GET /api/v1/cameras`; the router also serves `POST` there.
    let router = Router::new().route("/api/v1/cameras", axum::routing::get(ok).post(ok));
    let app = crate::auth::layer_for_tests(router, auth);
    let alice = log_in(&h, "alice").await;
    let resp = app
        .oneshot(unsafe_headers(req(Method::POST, "/api/v1/cameras"), &alice).build())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(resp.headers()[axum::http::header::ALLOW], "GET, HEAD");
    assert_eq!(CALLS.load(Ordering::SeqCst), 0, "the handler ran");
}
