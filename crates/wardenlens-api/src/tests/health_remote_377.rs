//! The `remote` field of the health body (ADR 0015 section 10, #377): the exact body per state,
//! the field's source, and that no name or address can reach it.

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use tower::ServiceExt as _;
use wardenlens_core::remote::{MemoryRemoteStatus, RemoteState, RemoteStatus};

use super::{
    FakeDirectory, FakeLister, FakeStatus, FakeStorage, FakeStore, LIMITS, body_string, build,
    get_req,
};

/// Every state with its exact health body, written out (TEST-8): not derived from `as_str`.
const BODIES: [(RemoteState, &str); 5] = [
    (
        RemoteState::NotConfigured,
        r#"{"status":"ok","remote":"not_configured"}"#,
    ),
    (RemoteState::Up, r#"{"status":"ok","remote":"up"}"#),
    (
        RemoteState::LoginRequired,
        r#"{"status":"ok","remote":"login_required"}"#,
    ),
    (RemoteState::Down, r#"{"status":"ok","remote":"down"}"#),
    (
        RemoteState::Unknown,
        r#"{"status":"ok","remote":"unknown"}"#,
    ),
];

fn bare() -> Router {
    build(
        std::sync::Arc::new(FakeStore::default()),
        FakeDirectory::default(),
        FakeStatus::default(),
        FakeStorage::default(),
        FakeLister::default(),
        wardenlens_core::storage::MemorySegmentFiles::new(),
        LIMITS,
    )
}

fn with<R: RemoteStatus + Send + Sync + 'static>(status: R) -> Router {
    crate::with_remote_status(bare(), status)
}

#[tokio::test]
async fn each_state_has_its_exact_body_without_a_credential() {
    for (state, expected) in BODIES {
        let resp = with(MemoryRemoteStatus::new(state))
            .oneshot(get_req("/api/v1/health", None))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{state:?}");
        assert_eq!(body_string(resp).await, expected, "{state:?}");
    }
}

#[tokio::test]
async fn the_body_follows_the_source_between_requests() {
    let fake = MemoryRemoteStatus::new(RemoteState::Up);
    let app = with(fake.clone());
    for (state, expected) in BODIES {
        fake.set(state);
        let resp = app
            .clone()
            .oneshot(get_req("/api/v1/health", None))
            .await
            .unwrap();
        assert_eq!(body_string(resp).await, expected, "{state:?}");
    }
}

#[tokio::test]
async fn a_router_never_given_a_source_says_unknown() {
    let resp = bare()
        .oneshot(get_req("/api/v1/health", None))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        body_string(resp).await,
        r#"{"status":"ok","remote":"unknown"}"#
    );
}

/// A source that holds a tailnet name and address next to its state. `RemoteStatus::current`
/// returns a `RemoteState`, a fixed enum that cannot carry either (TYPE-1), so by type nothing
/// can reach the handler; the test asserts the body regardless, so a later widening of the port
/// cannot leak without failing here.
struct Hostile {
    state: RemoteState,
    // Read by the `Debug` output only; the port never returns it.
    #[expect(dead_code, reason = "held to prove the port cannot carry it")]
    name: &'static str,
    #[expect(dead_code, reason = "held to prove the port cannot carry it")]
    address: &'static str,
}

impl RemoteStatus for Hostile {
    fn current(&self) -> RemoteState {
        self.state
    }
}

#[tokio::test]
async fn the_body_holds_no_substring_of_the_tailnet_name_or_address() {
    const NAME: &str = "nvr.example.ts.net";
    const ADDRESS: &str = "100.64.0.7";
    for (state, expected) in BODIES {
        let app = with(Hostile {
            state,
            name: NAME,
            address: ADDRESS,
        });
        let resp = app.oneshot(get_req("/api/v1/health", None)).await.unwrap();
        let body = body_string(resp).await;
        assert_eq!(body, expected, "{state:?}");
        for secret in [NAME, ADDRESS] {
            // Every window of three bytes or more: the whole secret is a window of itself, so
            // the sweep includes it.
            for len in 3..=secret.len() {
                for window in secret.as_bytes().windows(len) {
                    let window = std::str::from_utf8(window).unwrap();
                    assert!(!body.contains(window), "{state:?}: {window:?} in {body}");
                }
            }
        }
    }
}

#[tokio::test]
async fn health_stays_open_and_head_and_options_are_unchanged() {
    let app = with(MemoryRemoteStatus::new(RemoteState::Down));
    let head = Request::builder()
        .method("HEAD")
        .uri("/api/v1/health")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(head).await.unwrap();
    let plain = bare()
        .oneshot(
            Request::builder()
                .method("HEAD")
                .uri("/api/v1/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), plain.status());
    let options = Request::builder()
        .method("OPTIONS")
        .uri("/api/v1/health")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(options).await.unwrap();
    let plain = bare()
        .oneshot(
            Request::builder()
                .method("OPTIONS")
                .uri("/api/v1/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), plain.status());
    assert_eq!(
        resp.headers().get(header::ALLOW),
        plain.headers().get(header::ALLOW)
    );
}
