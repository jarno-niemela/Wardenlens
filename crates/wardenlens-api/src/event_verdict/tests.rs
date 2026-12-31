//! `POST /api/v1/events/{id}/verdict` (ticket #841) over a fake port: who may, with which proof, which bodies, and the answer
//! for each outcome.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use serde_json::{Value, json};
use tower::ServiceExt as _;
use wardenlens_core::events::{Event, EventId, EventKind, EventReview, ReviewError, Verdict};
use wardenlens_core::user::{PrincipalKey, Role};

use super::MAX_BODY;
use crate::tests::events_fake::{FakeEvents, event, judged};
use crate::tests::{FakeStore, body_string, router_with_store};
use crate::token::Token;
use crate::{EventSettings, with_events};

/// 2023-11-14T22:13:20Z.
const T0: i64 = 1_700_000_000_000;
const OK_BODY: &str = r#"{"verdict":"real"}"#;

/// Answers with `answer` and remembers which events it was asked for.
#[derive(Clone)]
pub(crate) struct FakeReview {
    answer: Result<Event, ReviewError>,
    asked: Arc<Mutex<Vec<(u64, PrincipalKey)>>>,
}

impl FakeReview {
    pub(crate) fn new(answer: Result<Event, ReviewError>) -> Self {
        let asked = Arc::default();
        Self { answer, asked }
    }

    pub(crate) fn asked(&self) -> Vec<u64> {
        self.asked.lock().unwrap().iter().map(|a| a.0).collect()
    }

    /// Who asked, in order.
    pub(crate) fn by(&self) -> Vec<PrincipalKey> {
        self.asked.lock().unwrap().iter().map(|a| a.1).collect()
    }
}

impl EventReview for FakeReview {
    fn make_real(
        &self,
        id: EventId,
        by: PrincipalKey,
    ) -> impl Future<Output = Result<Event, ReviewError>> + Send {
        self.asked.lock().unwrap().push((id.get(), by));
        std::future::ready(self.answer.clone())
    }
}

pub(crate) fn real_event() -> Event {
    let e = event(7, "cam-a", EventKind::Motion, T0, Some(T0 + 9_000));
    judged(e, Verdict::Real)
}

/// The router with this port, and an admin's and a viewer's token.
fn app(review: Option<&FakeReview>) -> (Router, String, String) {
    let store = FakeStore::default();
    let [admin, viewer] = [Role::Admin, Role::Viewer].map(|role| {
        let token = Token::generate().unwrap();
        store.add_role(&token, role);
        format!("Bearer {}", token.expose())
    });
    let router = router_with_store(
        Arc::new(store),
        crate::Extra {
            limits: crate::LIMITS,
            ui: None,
            sessions: None,
            table: crate::access::ROUTES,
        },
    );
    let mut settings = EventSettings::new(FakeEvents::new());
    if let Some(review) = review {
        settings = settings.with_review(review.clone());
    }
    (with_events(router, settings), admin, viewer)
}

async fn post(app: &Router, auth: &str, id: &str, body: impl Into<Body>) -> (StatusCode, String) {
    let request = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/v1/events/{id}/verdict"))
        .header(header::AUTHORIZATION, auth)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.into())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    (response.status(), body_string(response).await)
}

fn error(code: &str) -> String {
    json!({ "error": code }).to_string()
}

#[tokio::test]
async fn an_admin_gets_the_event_as_it_is_stored() {
    let review = FakeReview::new(Ok(real_event()));
    let (app, admin, _) = app(Some(&review));
    let (status, body) = post(&app, &admin, "7", OK_BODY).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    let event = json!({
        "id": 7, "camera": "cam-a", "kind": "motion", "sources": ["onvif"],
        "started_at": T0, "ended_at": T0 + 9_000, "end_reason": "stopped", "truncated": false,
        "verdict": "real", "filter_reason": null
    });
    assert_eq!(body, json!({ "event": event }));
    assert_eq!(review.asked(), [7]);
    // The port is told the public id of the token, which it logs.
    let secret = admin.strip_prefix("Bearer ").unwrap();
    let token = Token::parse(secret).unwrap();
    assert_eq!(review.by(), [PrincipalKey::Token(*token.id())]);
}

#[tokio::test]
async fn a_viewer_and_a_stranger_are_refused_before_the_port_is_asked() {
    let review = FakeReview::new(Ok(real_event()));
    let (app, _, viewer) = app(Some(&review));
    let got = post(&app, &viewer, "7", OK_BODY).await;
    assert_eq!(got, (StatusCode::FORBIDDEN, error("forbidden")));
    let got = post(&app, "Bearer nothing", "7", OK_BODY).await;
    assert_eq!(got.0, StatusCode::UNAUTHORIZED);
    assert_eq!(review.asked(), [0; 0]);
}

#[tokio::test]
async fn any_other_body_is_400_and_changes_nothing() {
    assert_eq!(MAX_BODY, 1024, "ADR 0017 section 8");
    let review = FakeReview::new(Ok(real_event()));
    let (app, admin, _) = app(Some(&review));
    let long = format!("{OK_BODY}{}", " ".repeat(MAX_BODY + 1 - OK_BODY.len()));
    let bodies = [
        "",
        "{}",
        "null",
        "\"real\"",
        r#"["real"]"#,
        r#"[{"verdict":"real"}]"#,
        r#"{"verdict":"filtered"}"#,
        r#"{"verdict":"none"}"#,
        r#"{"verdict":"pending"}"#,
        r#"{"verdict":"Real"}"#,
        r#"{"verdict":"real "}"#,
        r#"{"verdict":null}"#,
        r#"{"verdict":2}"#,
        r#"{"verdict":["real"]}"#,
        r#"{"verdict":{"real":null}}"#,
        r#"{"Verdict":"real"}"#,
        r#"{"verdict":"real","reason":"marked"}"#,
        r#"{"verdict":"real","verdict":"real"}"#,
        r#"{"verdict":"filtered","verdict":"real"}"#,
        r#"{"verdict":"real"} x"#,
        r#"{"verdict":"real""#,
        "verdict=real",
        &long,
    ];
    for body in bodies {
        let got = post(&app, &admin, "7", body.to_owned()).await;
        assert_eq!(
            got,
            (StatusCode::BAD_REQUEST, error("bad_request")),
            "{body:?}"
        );
    }
    let got = post(&app, &admin, "7", vec![0xff, 0xfe]).await;
    assert_eq!(got.0, StatusCode::BAD_REQUEST);
    assert_eq!(review.asked(), [0; 0]);

    let longest = format!("{OK_BODY}{}", " ".repeat(MAX_BODY - OK_BODY.len()));
    for body in ["\n{ \"verdict\" : \"\\u0072eal\" }\t".to_owned(), longest] {
        let got = post(&app, &admin, "7", body.clone()).await;
        assert_eq!(got.0, StatusCode::OK, "{body:?}");
    }
}

#[tokio::test]
async fn an_id_that_is_none_is_400() {
    let review = FakeReview::new(Ok(real_event()));
    let (app, admin, _) = app(Some(&review));
    for id in [
        "0",
        "-1",
        "+7",
        "007",
        "7.0",
        "x",
        "%20",
        "9223372036854775808",
        "99999999999999999999999",
    ] {
        let got = post(&app, &admin, id, OK_BODY).await;
        assert_eq!(got, (StatusCode::BAD_REQUEST, error("bad_request")), "{id}");
    }
    assert_eq!(
        post(&app, &admin, "9223372036854775807", OK_BODY).await.0,
        StatusCode::OK
    );
    assert_eq!(review.asked(), [u64::try_from(i64::MAX).unwrap()]);
}

#[tokio::test]
async fn another_content_type_is_415() {
    let review = FakeReview::new(Ok(real_event()));
    let (app, admin, _) = app(Some(&review));
    for content_type in [
        None,
        Some("text/plain"),
        Some("application/x-www-form-urlencoded"),
    ] {
        let mut request = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/events/7/verdict")
            .header(header::AUTHORIZATION, &admin);
        if let Some(t) = content_type {
            request = request.header(header::CONTENT_TYPE, t);
        }
        let request = request.body(Body::from(OK_BODY)).unwrap();
        let status = app.clone().oneshot(request).await.unwrap().status();
        assert_eq!(
            status,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "{content_type:?}"
        );
    }
    assert_eq!(review.asked(), [0; 0]);
}

#[tokio::test]
async fn each_failure_has_its_answer() {
    let cases = [
        (
            ReviewError::UnknownEvent,
            StatusCode::NOT_FOUND,
            "not_found",
        ),
        (ReviewError::WrongKind, StatusCode::CONFLICT, "not_motion"),
        (
            ReviewError::Unavailable,
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
        ),
        (
            ReviewError::NotKnownYet,
            StatusCode::SERVICE_UNAVAILABLE,
            "not_known_yet",
        ),
        (
            ReviewError::Failed,
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
        ),
    ];
    for (cause, status, code) in cases {
        let (app, admin, _) = app(Some(&FakeReview::new(Err(cause))));
        let got = post(&app, &admin, "7", OK_BODY).await;
        assert_eq!(got, (status, error(code)), "{cause:?}");
    }
}

/// A service whose events cannot be changed says "later", and a bad request is still a bad request.
#[tokio::test]
async fn without_the_port_it_is_503() {
    let (app, admin, _) = app(None);
    let got = post(&app, &admin, "7", OK_BODY).await;
    assert_eq!(got, (StatusCode::SERVICE_UNAVAILABLE, error("unavailable")));
    assert_eq!(
        post(&app, &admin, "7", "{}").await.0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn only_post_is_allowed() {
    let (app, admin, _) = app(None);
    for method in [Method::GET, Method::PUT, Method::DELETE] {
        let request = Request::builder()
            .method(method.clone())
            .uri("/api/v1/events/7/verdict")
            .header(header::AUTHORIZATION, &admin)
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(
            response.status(),
            StatusCode::METHOD_NOT_ALLOWED,
            "{method}"
        );
        assert_eq!(response.headers()[header::ALLOW], "POST");
    }
}
