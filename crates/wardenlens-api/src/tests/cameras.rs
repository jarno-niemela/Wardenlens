//! Camera route tests with synthetic cameras (documentation address ranges only).

use std::collections::HashMap;
use std::num::NonZeroU16;
use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use tower::ServiceExt as _;
use wardenlens_core::camera::{
    Camera, CameraId, Credential, DisplayName, Host, LinkState, LinkStatus, ModelRef, RtspPath,
    StreamSet,
};
use wardenlens_core::connection::FailureKind;
use wardenlens_core::time::Timestamp;

use super::{FakeDirectory, FakeStatus, FakeStore, body_string, get_req};
use crate::token::Token;
use crate::{LIMITS, build};

const USER: &str = "synthuser-4417";
const PASSWORD: &str = "synthpass-9031";

fn camera(id: &str, host: &str, sub: Option<&str>) -> Camera {
    Camera::new(
        CameraId::new(id).unwrap(),
        DisplayName::new("Synthetic Cam").unwrap(),
        ModelRef::new("acme", "model-1").unwrap(),
        Host::new(host).unwrap(),
        NonZeroU16::new(554).unwrap(),
        StreamSet::new(
            RtspPath::new("/main").unwrap(),
            sub.map(|s| RtspPath::new(s).unwrap()),
        ),
    )
}

fn status(state: LinkState, since: i64) -> LinkStatus {
    LinkStatus {
        state,
        since: Timestamp::from_unix_millis(since),
        last_failure: None,
        attempts: 0,
    }
}

fn app_of(dir: FakeDirectory, st: FakeStatus) -> (Router, String) {
    let store = FakeStore::default();
    let token = Token::generate().unwrap();
    store.add(&token, false);
    let auth = format!("Bearer {}", token.expose());
    (
        build(
            Arc::new(store),
            dir,
            st,
            super::FakeStorage::default(),
            super::FakeLister::default(),
            wardenlens_core::storage::MemorySegmentFiles::new(),
            LIMITS,
        ),
        auth,
    )
}

async fn fetch(app: &Router, path: &str, auth: Option<&str>) -> (StatusCode, String) {
    let resp = app.clone().oneshot(get_req(path, auth)).await.unwrap();
    (resp.status(), body_string(resp).await)
}

fn two_cameras() -> (Router, String) {
    let dir = FakeDirectory {
        cameras: vec![
            camera("cam-a", "192.0.2.10", Some("/sub")),
            camera("cam-b", "2001:db8::1", None),
        ],
        fail: false,
        ..FakeDirectory::default()
    };
    let st = FakeStatus(HashMap::from([(
        "cam-a".to_owned(),
        status(LinkState::Streaming, 1_700_000_000_000),
    )]));
    app_of(dir, st)
}

#[tokio::test]
async fn list_returns_cameras_with_state() {
    let (app, auth) = two_cameras();
    let (code, body) = fetch(&app, "/api/v1/cameras", Some(&auth)).await;
    assert_eq!(code, StatusCode::OK);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    let a = &v["cameras"][0];
    assert_eq!(a["id"], "cam-a");
    assert_eq!(a["display_name"], "Synthetic Cam");
    assert_eq!(a["model"]["vendor"], "acme");
    assert_eq!(a["model"]["model"], "model-1");
    assert_eq!(a["host"], "192.0.2.10");
    assert_eq!(a["streams"]["main"], "/main");
    assert_eq!(a["streams"]["sub"], "/sub");
    assert_eq!(a["connection"]["state"], "streaming");
    assert_eq!(a["connection"]["since"], 1_700_000_000_000_i64);
    let b = &v["cameras"][1];
    assert_eq!(b["id"], "cam-b");
    assert!(b["streams"].get("sub").is_none());
    assert!(b["connection"].is_null());
}

/// #780: a camera with an event source says so on both routes and one without says `none`; the channel
/// itself is not served.
#[tokio::test]
async fn event_source_says_whether_one_is_configured() {
    use wardenlens_core::catalogue::EventSource;
    let mut cases: Vec<(Option<EventSource>, &str)> = vec![(None, "none")];
    cases.extend(EventSource::ALL.map(|s| (Some(s), "configured")));
    for (source, wire) in cases {
        let dir = FakeDirectory {
            cameras: vec![camera("cam-a", "192.0.2.10", None).with_event_source(source)],
            ..FakeDirectory::default()
        };
        let (app, auth) = app_of(dir, FakeStatus::default());
        let (_, one) = fetch(&app, "/api/v1/cameras/cam-a", Some(&auth)).await;
        let (_, list) = fetch(&app, "/api/v1/cameras", Some(&auth)).await;
        let one: serde_json::Value = serde_json::from_str(&one).unwrap();
        let list: serde_json::Value = serde_json::from_str(&list).unwrap();
        assert_eq!(one["event_source"], wire, "{source:?}");
        assert_eq!(list["cameras"][0]["event_source"], wire, "{source:?}");
    }
}

#[tokio::test]
async fn empty_list_is_ok() {
    let (app, auth) = app_of(FakeDirectory::default(), FakeStatus::default());
    let (code, body) = fetch(&app, "/api/v1/cameras", Some(&auth)).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(body, r#"{"cameras":[]}"#);
}

#[tokio::test]
async fn get_returns_one_camera() {
    let (app, auth) = two_cameras();
    let (code, body) = fetch(&app, "/api/v1/cameras/cam-a", Some(&auth)).await;
    assert_eq!(code, StatusCode::OK);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["id"], "cam-a");
    assert_eq!(v["connection"]["state"], "streaming");
}

#[tokio::test]
async fn every_state_maps_to_its_wire_name() {
    let degraded = |k| LinkState::Degraded(k);
    let cases = [
        (LinkState::Streaming, "streaming", None),
        (LinkState::Connecting, "connecting", None),
        (LinkState::Backoff, "backoff", None),
        (degraded(FailureKind::Auth), "degraded", Some("auth")),
        (degraded(FailureKind::Timeout), "degraded", Some("timeout")),
        (degraded(FailureKind::Refused), "degraded", Some("refused")),
        (
            degraded(FailureKind::Protocol),
            "degraded",
            Some("protocol"),
        ),
        (degraded(FailureKind::Denied), "degraded", Some("denied")),
        (degraded(FailureKind::Other), "degraded", Some("other")),
    ];
    for (state, name, kind_name) in cases {
        let dir = FakeDirectory {
            cameras: vec![camera("cam-a", "192.0.2.10", None)],
            ..FakeDirectory::default()
        };
        let st = FakeStatus(HashMap::from([("cam-a".to_owned(), status(state, 5))]));
        let (app, auth) = app_of(dir, st);
        let (_, body) = fetch(&app, "/api/v1/cameras/cam-a", Some(&auth)).await;
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["connection"]["state"], name);
        assert_eq!(v["connection"]["since"], 5);
        match kind_name {
            Some(k) => assert_eq!(v["connection"]["error_kind"], k),
            None => assert!(v["connection"].get("error_kind").is_none()),
        }
    }
}

#[tokio::test]
async fn connection_carries_attempts_always_and_last_failure_once_one_failed() {
    use wardenlens_core::camera::LastFailure;
    let kinds = [
        (FailureKind::Auth, "auth"),
        (FailureKind::Timeout, "timeout"),
        (FailureKind::Refused, "refused"),
        (FailureKind::Protocol, "protocol"),
        (FailureKind::Denied, "denied"),
        (FailureKind::Other, "other"),
    ];
    for (kind, name) in kinds {
        let dir = FakeDirectory {
            cameras: vec![camera("cam-a", "192.0.2.10", None)],
            ..FakeDirectory::default()
        };
        let mut failed = status(LinkState::Backoff, 5);
        failed.last_failure = Some(LastFailure {
            kind,
            at: Timestamp::from_unix_millis(1_700_000_000_123),
        });
        failed.attempts = 7;
        let st = FakeStatus(HashMap::from([("cam-a".to_owned(), failed)]));
        let (app, auth) = app_of(dir, st);
        let (_, body) = fetch(&app, "/api/v1/cameras/cam-a", Some(&auth)).await;
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        let c = &v["connection"];
        assert_eq!(c["state"], "backoff");
        assert_eq!(c["since"], 5);
        assert_eq!(c["attempts"], 7);
        assert_eq!(c["last_failure"]["kind"], name);
        assert_eq!(c["last_failure"]["at"], 1_700_000_000_123_i64);
        // Exactly kind and time: nothing else of a failure can be served.
        assert_eq!(c["last_failure"].as_object().unwrap().len(), 2);
        assert!(
            c.get("error_kind").is_none(),
            "error_kind stays degraded-only"
        );
    }
    // No failure yet: attempts is still there, last_failure is absent.
    let dir = FakeDirectory {
        cameras: vec![camera("cam-a", "192.0.2.10", None)],
        ..FakeDirectory::default()
    };
    let st = FakeStatus(HashMap::from([(
        "cam-a".to_owned(),
        status(LinkState::Streaming, 5),
    )]));
    let (app, auth) = app_of(dir, st);
    let (_, body) = fetch(&app, "/api/v1/cameras/cam-a", Some(&auth)).await;
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["connection"]["attempts"], 0);
    assert!(v["connection"].get("last_failure").is_none());
}

#[tokio::test]
async fn invalid_id_is_400_and_unknown_is_404() {
    let (app, auth) = two_cameras();
    // Valid slugs that are unknown, and every kind of malformed id.
    let (code, body) = fetch(&app, "/api/v1/cameras/nosuch", Some(&auth)).await;
    assert_eq!(code, StatusCode::NOT_FOUND);
    assert_eq!(body, r#"{"error":"not_found"}"#);
    for bad in [
        "Cam-A",
        "1cam",
        "-a",
        "a_b",
        "%2e%2e",
        "..",
        "a%2Fb",
        "cam%00",
        "%FF",
        "%C3",
        "caf%C3%A9",
        "%20",
        &"a".repeat(33),
    ] {
        let (code, body) = fetch(&app, &format!("/api/v1/cameras/{bad}"), Some(&auth)).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(body, r#"{"error":"bad_request"}"#, "{bad}");
    }
}

#[tokio::test]
async fn directory_failure_is_a_bare_500() {
    let dir = FakeDirectory {
        cameras: Vec::new(),
        fail: true,
        ..FakeDirectory::default()
    };
    let (app, auth) = app_of(dir, FakeStatus::default());
    for path in ["/api/v1/cameras", "/api/v1/cameras/cam-a"] {
        let (code, body) = fetch(&app, path, Some(&auth)).await;
        assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR, "{path}");
        assert_eq!(body, r#"{"error":"internal_error"}"#, "{path}");
    }
}

#[tokio::test]
async fn camera_routes_require_a_token() {
    let (app, _) = two_cameras();
    for path in [
        "/api/v1/cameras",
        "/api/v1/cameras/cam-a",
        "/api/v1/cameras/nosuch",
        "/api/v1/cameras/BAD",
    ] {
        let (code, body) = fetch(&app, path, None).await;
        assert_eq!(code, StatusCode::UNAUTHORIZED, "{path}");
        assert_eq!(body, super::UNAUTHORIZED_BODY, "{path}");
    }
}

/// The credential of a camera is held next to it (as the vault would), yet no byte of it
/// may appear in any response.
#[tokio::test]
async fn responses_never_contain_credentials() {
    use secrecy::{ExposeSecret, SecretString};
    let cred = Credential::new(USER, SecretString::from(PASSWORD));
    let dir = FakeDirectory {
        cameras: vec![camera("cam-a", "192.0.2.10", Some("/sub"))],
        credentials: HashMap::from([("cam-a".to_owned(), cred)]),
        ..FakeDirectory::default()
    };
    // Self-check: the fake really holds the secrets the assertions below look for.
    let held = &dir.credentials["cam-a"];
    assert_eq!(held.user, USER);
    assert_eq!(held.password.expose_secret(), PASSWORD);
    let (app, auth) = app_of(dir, FakeStatus::default());
    for path in ["/api/v1/cameras", "/api/v1/cameras/cam-a"] {
        let (_, body) = fetch(&app, path, Some(&auth)).await;
        assert!(!body.contains(USER), "{path}");
        assert!(!body.contains(PASSWORD), "{path}");
        let lower = body.to_ascii_lowercase();
        for word in ["password", "credential", "secret", "user", "token"] {
            assert!(!lower.contains(word), "{path}: {word}");
        }
    }
}

/// Stream paths are served structurally redacted: every value after `=` is `***`.
#[tokio::test]
async fn stream_paths_are_redacted_in_every_response() {
    let main = RtspPath::new("/cam/realmonitor?channel=1&pin=synthpin-31;k=v").unwrap();
    let sub = RtspPath::new("/h264/ch1/sub?streamtype=1&tok=synthtok-55").unwrap();
    let cam = Camera::new(
        CameraId::new("cam-a").unwrap(),
        DisplayName::new("Synthetic Cam").unwrap(),
        ModelRef::new("acme", "model-1").unwrap(),
        Host::new("192.0.2.10").unwrap(),
        NonZeroU16::new(554).unwrap(),
        StreamSet::new(main, Some(sub)),
    );
    let dir = FakeDirectory {
        cameras: vec![cam],
        ..FakeDirectory::default()
    };
    let (app, auth) = app_of(dir, FakeStatus::default());
    for path in ["/api/v1/cameras", "/api/v1/cameras/cam-a"] {
        let (_, body) = fetch(&app, path, Some(&auth)).await;
        assert!(
            !body.contains("synthpin") && !body.contains("synthtok"),
            "{body}"
        );
        assert!(
            body.contains("/cam/realmonitor?channel=***&pin=***"),
            "{body}"
        );
        assert!(
            body.contains("/h264/ch1/sub?streamtype=***&tok=***"),
            "{body}"
        );
    }
}

#[test]
fn dto_debug_hides_host_name_and_paths() {
    let dto = crate::cameras::camera_dto(&camera("cam-a", "192.0.2.10", None), None);
    let shown = format!("{dto:?} {:?}", [&dto]);
    for secret in ["192.0.2.10", "Synthetic Cam", "/main", "acme"] {
        assert!(!shown.contains(secret), "{shown}");
    }
}

#[tokio::test]
async fn openapi_documents_both_routes_with_schemas() {
    let (app, auth) = two_cameras();
    let (_, body) = fetch(&app, "/api/v1/openapi.json", Some(&auth)).await;
    let doc: serde_json::Value = serde_json::from_str(&body).unwrap();
    let list = &doc["paths"]["/api/v1/cameras"]["get"]["responses"]["200"];
    assert_eq!(
        list["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/CameraList"
    );
    let one = &doc["paths"]["/api/v1/cameras/{id}"]["get"];
    assert_eq!(
        one["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/CameraDto"
    );
    assert!(one["responses"]["400"].is_object());
    assert!(one["responses"]["404"].is_object());
    let schemas = doc["components"]["schemas"].as_object().unwrap();
    for name in [
        "CameraDto",
        "CameraList",
        "ConnectionDto",
        "ConnectionStateDto",
    ] {
        assert!(schemas.contains_key(name), "{name}");
    }
    // No schema property may name a credential (descriptions may say "no credential").
    let mut names = Vec::new();
    for schema in schemas.values() {
        if let Some(props) = schema["properties"].as_object() {
            names.extend(props.keys().map(|k| k.to_ascii_lowercase()));
        }
    }
    assert!(names.contains(&"display_name".to_owned()));
    for name in &names {
        for word in ["password", "credential", "secret", "user", "token", "pass"] {
            assert!(!name.contains(word), "{name}");
        }
    }
}

/// #225: the response says whether Basic authentication is allowed for a camera, and shows false
/// unless the operator opted in.
#[tokio::test]
async fn allow_basic_auth_is_shown_per_camera_and_off_by_default() {
    let dir = FakeDirectory {
        cameras: vec![
            camera("cam-a", "192.0.2.10", None),
            camera("cam-b", "192.0.2.11", None).with_allow_basic_auth(true),
        ],
        ..FakeDirectory::default()
    };
    let (app, auth) = app_of(dir, FakeStatus::default());
    let (_, body) = fetch(&app, "/api/v1/cameras", Some(&auth)).await;
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    let flags: Vec<_> = v["cameras"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["id"].as_str().unwrap(), c["allow_basic_auth"].as_bool()))
        .collect();
    assert_eq!(flags, [("cam-a", Some(false)), ("cam-b", Some(true))]);
    for (id, want) in [("cam-a", false), ("cam-b", true)] {
        let (_, body) = fetch(&app, &format!("/api/v1/cameras/{id}"), Some(&auth)).await;
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["allow_basic_auth"], want, "{id}");
    }
}
