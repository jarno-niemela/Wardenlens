//! The live route behind the cookie rules (#301): a session caller without the CSRF header is
//! refused by the layer before the handler, so nothing is subscribed and no slot is taken.

use super::*;
use crate::access::ROUTES;
use crate::tests::live::{Fake, limits};
use crate::{LiveSettings, ShutdownSignal, with_live};

#[tokio::test]
async fn a_cookie_caller_without_the_csrf_header_is_403_and_subscribes_nothing() {
    let h = harness();
    let fake = Fake::default();
    let settings = LiveSettings::new(fake.clone(), limits(|_| {}), ShutdownSignal::never());
    let app = with_live(
        crate::tests::router_with_extra(crate::Extra {
            limits: crate::LIMITS,
            ui: None,
            sessions: Some(routes_shared(h.svc.clone())),
            table: ROUTES,
        }),
        settings.clone(),
    );
    let alice = log_in(&h, "alice").await;
    let resp = app
        .clone()
        .oneshot(with_session(req(Method::GET, "/api/v1/cameras/cam-a/live"), &alice).build())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(body_of(resp).await, r#"{"error":"csrf_failed"}"#);
    assert_eq!(settings.open_streams(), 0);
    assert_eq!(fake.calls().len(), 0);
}
