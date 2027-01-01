//! `GET` and `PUT /api/v1/cameras/{id}/motion-mask` (ticket #831) over a fake port: who may, which bodies, and the answer for
//! each outcome.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use serde_json::{Value, json};
use tower::ServiceExt as _;
use wardenlens_core::camera::CameraId;
use wardenlens_core::events::VerdictCounts;
use wardenlens_core::motion::{
    AreaMark, AreasEdit, Cell, CellSet, EditableAreas, FilterSwitch, LearnedArea, LearningProgress,
    MaskEdit, MaskEffect, MaskError, MaskState, MaskView, Mode, ModeProgress, MotionMask,
    MotionMasks, NotAnalysed,
};
use wardenlens_core::time::Timestamp;
use wardenlens_core::user::Role;

use super::MAX_BODY;
use crate::tests::{FakeStore, body_string, router_with_store};
use crate::token::Token;
use crate::with_motion_masks;

const PATH: &str = "/api/v1/cameras/cam-a/motion-mask";
pub(crate) const OK_BODY: &str = r#"{"revision":"4-7","read_in_block":90,"filter":false,"added":[[0,0],[31,23]],"removed":[[5,6]],"locked":[[7,8]],"not_watched":[[9,20],[10,20]]}"#;

/// Answers with `answer` and remembers what it was asked.
#[derive(Clone)]
pub(crate) struct FakeMasks {
    answer: Result<MaskView, MaskError>,
    views: Arc<Mutex<Vec<String>>>,
    edits: Arc<Mutex<Vec<(String, MaskEdit)>>>,
}

impl FakeMasks {
    pub(crate) fn new(answer: Result<MaskView, MaskError>) -> Self {
        Self {
            answer,
            views: Arc::default(),
            edits: Arc::default(),
        }
    }

    pub(crate) fn edits(&self) -> Vec<(String, MaskEdit)> {
        self.edits.lock().unwrap().clone()
    }

    fn views(&self) -> Vec<String> {
        self.views.lock().unwrap().clone()
    }
}

impl MotionMasks for FakeMasks {
    fn view(&self, camera: &CameraId) -> impl Future<Output = Result<MaskView, MaskError>> + Send {
        self.views.lock().unwrap().push(camera.to_string());
        std::future::ready(self.answer.clone())
    }

    fn edit(
        &self,
        camera: &CameraId,
        edit: MaskEdit,
    ) -> impl Future<Output = Result<MaskView, MaskError>> + Send {
        let asked = (camera.to_string(), edit);
        self.edits.lock().unwrap().push(asked);
        std::future::ready(self.answer.clone())
    }
}

fn cells(cells: &[(u8, u8)]) -> CellSet {
    let cell = |(column, row): &(u8, u8)| Cell::new(*column, *row).unwrap();
    cells.iter().map(cell).collect()
}

fn marks() -> AreasEdit {
    let marks = [
        (AreaMark::Added, 0, 0),
        (AreaMark::Added, 31, 23),
        (AreaMark::Removed, 5, 6),
        (AreaMark::Locked, 7, 8),
        (AreaMark::NotWatched, 9, 20),
        (AreaMark::NotWatched, 10, 20),
    ];
    AreasEdit::new(marks, FilterSwitch::Off).unwrap()
}

pub(crate) fn view() -> MaskView {
    let mut mask = MotionMask::new();
    mask.edit_areas(&marks());
    let area = |of: &[_], is_new| LearnedArea {
        cells: cells(of),
        is_new,
    };
    let of_mode = |learned_cells, moved_cells, most_hours| ModeProgress {
        learned_cells,
        moved_cells,
        most_hours,
    };
    let user = Box::new(EditableAreas {
        revision: "4-8".to_owned(),
        view: "4".to_owned(),
        read_in_block: 91,
        areas: mask.areas().clone(),
    });
    MaskView {
        state: MaskState::Known(MaskEffect::Off, user),
        mode: Some(Mode::Infrared),
        learned_by_day: vec![area(&[(1, 2), (2, 2)], true), area(&[(9, 9)], false)],
        learned_in_infrared: vec![area(&[(3, 4)], false)],
        counts: VerdictCounts {
            real: 1,
            none: 2,
            filtered: [3, 4, 5, 6],
        },
        counts_since: Some(Timestamp::from_unix_millis(1_768_478_400_123)),
        progress: Some(LearningProgress {
            blocks: 91,
            hours: 7,
            slots: 11,
            day: of_mode(3, 12, 336),
            infrared: of_mode(1, 0, 0),
        }),
    }
}

/// The router with this port, and an admin's and a viewer's token.
fn app(masks: Option<&FakeMasks>) -> (Router, Token, Token) {
    let store = FakeStore::default();
    let [admin, viewer] = [Role::Admin, Role::Viewer].map(|role| {
        let token = Token::generate().unwrap();
        store.add_role(&token, role);
        token
    });
    let extra = crate::Extra {
        limits: crate::LIMITS,
        ui: None,
        sessions: None,
        table: crate::access::ROUTES,
    };
    let mut router = router_with_store(Arc::new(store), extra);
    if let Some(masks) = masks {
        router = with_motion_masks(router, masks.clone());
    }
    (router, admin, viewer)
}

/// Status, `Retry-After` and body.
type Got = (StatusCode, Option<String>, String);

async fn send(app: &Router, request: Request<Body>) -> Got {
    let response = app.clone().oneshot(request).await.unwrap();
    let retry = response.headers().get(header::RETRY_AFTER);
    let retry = retry.map(|value| value.to_str().unwrap().to_owned());
    (response.status(), retry, body_string(response).await)
}

fn request(method: Method, path: &str, by: &str, body: impl Into<Body>) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {by}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.into())
        .unwrap()
}

async fn put(app: &Router, by: &Token, body: impl Into<Body>) -> Got {
    send(app, request(Method::PUT, PATH, &by.expose(), body)).await
}

async fn get(app: &Router, by: &Token) -> Got {
    send(app, request(Method::GET, PATH, &by.expose(), "")).await
}

fn json_of(got: &Got) -> Value {
    serde_json::from_str(&got.2).unwrap()
}

fn error(code: &str) -> String {
    json!({ "error": code }).to_string()
}

#[tokio::test]
async fn a_viewer_reads_the_whole_mask() {
    let masks = FakeMasks::new(Ok(view()));
    let (app, admin, viewer) = app(Some(&masks));
    let got = get(&app, &viewer).await;
    assert_eq!(got.0, StatusCode::OK);
    let expected = json!({
        "columns": 32, "rows": 24,
        "state": "off", "cause": null, "mode": "infrared",
        "learned": {
            "day": [{"cells": [[1, 2], [2, 2]], "new": true}, {"cells": [[9, 9]], "new": false}],
            "infrared": [{"cells": [[3, 4]], "new": false}],
        },
        "revision": "4-8", "view": "4", "read_in_block": 91, "filter": false,
        "added": [[0, 0], [31, 23]], "removed": [[5, 6]], "locked": [[7, 8]], "not_watched": [[9, 20], [10, 20]],
        "counts": {"since": 1_768_478_400_123_i64, "real": 1, "none": 2, "filtered": {"usual_motion": 3, "streak": 4, "light_change": 5, "not_watched": 6}},
        "progress": {
            "blocks": 91, "hours": 7, "slots": 11,
            "day": {"learned_cells": 3, "moved_cells": 12, "most_hours": 336},
            "infrared": {"learned_cells": 1, "moved_cells": 0, "most_hours": 0},
        },
    });
    assert_eq!(json_of(&got), expected);
    assert_eq!(json_of(&get(&app, &admin).await), expected);
    assert_eq!(masks.views(), ["cam-a", "cam-a"]);
}

/// The names are those of the ADR.
#[tokio::test]
async fn every_state_and_every_cause_has_its_name() {
    use NotAnalysed as N;
    let MaskState::Known(_, user) = view().state else {
        panic!("the areas are known");
    };
    let known = |effect| MaskState::Known(effect, user.clone());
    let mut states = vec![
        (MaskState::Loading, "loading", None),
        (MaskState::AreasUnreadable, "areas_unreadable", None),
        (known(MaskEffect::Off), "off", None),
        (known(MaskEffect::Learning), "learning", None),
        (known(MaskEffect::Active), "active", None),
        (known(MaskEffect::TooLarge), "too_large", None),
    ];
    for (cause, name) in [
        (N::Disabled, "disabled"),
        (N::NoSubStream, "no_sub_stream"),
        (N::CodecUnsupported, "codec_unsupported"),
        (N::SourceDown, "source_down"),
        (N::DecoderMissing, "decoder_missing"),
        (N::SandboxUnavailable, "sandbox_unavailable"),
        (N::DecoderFailed, "decoder_failed"),
        (N::WarmingUp, "warming_up"),
    ] {
        let state = known(MaskEffect::NotAnalysed(cause));
        states.push((state, "not_analysed", Some(name)));
    }
    for (state, name, cause) in states {
        let masks = FakeMasks::new(Ok(MaskView { state, ..view() }));
        let (app, _, viewer) = app(Some(&masks));
        let body = json_of(&get(&app, &viewer).await);
        assert_eq!(
            (&body["state"], &body["cause"]),
            (&json!(name), &json!(cause))
        );
    }
}

#[tokio::test]
async fn without_known_areas_there_is_nothing_to_send_back() {
    let unknown = MaskView {
        state: MaskState::AreasUnreadable,
        mode: Some(Mode::Day),
        progress: None,
        counts_since: None,
        ..view()
    };
    let (app, _, viewer) = app(Some(&FakeMasks::new(Ok(unknown))));
    let body = json_of(&get(&app, &viewer).await);
    for name in [
        "revision",
        "view",
        "read_in_block",
        "filter",
        "added",
        "removed",
        "locked",
        "progress",
    ] {
        assert_eq!(body.get(name), Some(&Value::Null), "{name}");
    }
    assert_eq!(body["counts"].get("since"), Some(&Value::Null));
    assert_eq!(body["mode"], "day");
}

#[tokio::test]
async fn an_admin_replaces_the_areas_and_gets_the_mask_as_it_is_then() {
    let masks = FakeMasks::new(Ok(view()));
    let (app, admin, viewer) = app(Some(&masks));
    let got = put(&app, &admin, OK_BODY).await;
    assert_eq!(got.0, StatusCode::OK, "{}", got.2);
    assert_eq!(json_of(&got), json_of(&get(&app, &viewer).await));
    let expected = MaskEdit {
        revision: "4-7".to_owned(),
        areas: marks().read_in(90),
        by: format!("token {}", admin.id()),
    };
    assert_eq!(masks.edits(), [("cam-a".to_owned(), expected)]);

    let on = r#"{"revision":"4-0","read_in_block":0,"filter":true,"added":[],"removed":[],"locked":[],"not_watched":[]}"#;
    assert_eq!(put(&app, &admin, on).await.0, StatusCode::OK);
    let none = AreasEdit::new([], FilterSwitch::On).unwrap().read_in(0);
    assert_eq!(masks.edits()[1].1.areas, none);
}

#[tokio::test]
async fn a_viewer_and_a_stranger_change_nothing() {
    let masks = FakeMasks::new(Ok(view()));
    let (app, _, viewer) = app(Some(&masks));
    let got = put(&app, &viewer, OK_BODY).await;
    assert_eq!(got, (StatusCode::FORBIDDEN, None, error("forbidden")));
    for method in [Method::GET, Method::PUT] {
        let got = send(&app, request(method, PATH, "nothing", OK_BODY)).await;
        assert_eq!(got.0, StatusCode::UNAUTHORIZED);
    }
    assert_eq!((masks.edits().len(), masks.views().len()), (0, 0));
}

/// [`OK_BODY`] with one field replaced; `None` leaves it out.
fn with(field: &str, value: Option<Value>) -> String {
    let mut body: Value = serde_json::from_str(OK_BODY).unwrap();
    let fields = body.as_object_mut().unwrap();
    match value {
        Some(value) => fields.insert(field.to_owned(), value),
        None => fields.remove(field),
    };
    body.to_string()
}

#[tokio::test]
async fn every_other_body_is_400_and_changes_nothing() {
    let masks = FakeMasks::new(Ok(view()));
    let (app, admin, _) = app(Some(&masks));
    let mut bodies: Vec<String> = [
        "",
        "null",
        "{}",
        r#"["4-7",90,false,[],[],[]]"#,
        &format!("{OK_BODY}x"),
        &OK_BODY[..OK_BODY.len() - 1],
        &OK_BODY.replace("\"filter\"", "\"filter\":true,\"filter\""),
    ]
    .map(str::to_owned)
    .into();
    for field in [
        "revision",
        "read_in_block",
        "filter",
        "added",
        "removed",
        "locked",
        "not_watched",
    ] {
        bodies.push(with(field, None));
        bodies.push(with(field, Some(Value::Null)));
    }
    let wrong = [
        ("revision", json!(7)),
        ("read_in_block", json!(-1)),
        ("read_in_block", json!(4_294_967_296_u64)),
        ("filter", json!("off")),
        ("by", json!("user 1")),
        ("learned", json!([])),
        // Outside the grid, on both sides and far away.
        ("added", json!([[32, 0]])),
        ("removed", json!([[0, 24]])),
        ("locked", json!([[256, 0]])),
        ("locked", json!([[4_294_967_296_u64, 0]])),
        ("locked", json!([[-1, 0]])),
        ("locked", json!([[1.5, 0]])),
        ("locked", json!([[1]])),
        ("locked", json!([[1, 2, 3]])),
        ("locked", json!([{"column": 1, "row": 2}])),
        // Twice, and with two marks.
        ("added", json!([[1, 1], [1, 1]])),
        ("added", json!([[7, 8]])),
        ("removed", json!([[7, 8]])),
        ("added", json!([[5, 6]])),
        ("not_watched", json!([[32, 0]])),
        ("not_watched", json!([[1, 1], [1, 1]])),
        ("not_watched", json!([[7, 8]])),
        // 76 cells are left that are watched.
        ("not_watched", json!(after(76))),
    ];
    bodies.extend(wrong.map(|(field, value)| with(field, Some(value))));
    for body in bodies {
        let got = put(&app, &admin, body.clone()).await;
        let expected = (StatusCode::BAD_REQUEST, None, error("bad_request"));
        assert_eq!(got, expected, "{body}");
    }
    assert_eq!(masks.edits(), []);
}

/// All cells but the first `watched`.
fn after(watched: usize) -> Vec<[u32; 2]> {
    let all = (0..24).flat_map(|row| (0..32).map(move |column| [column, row]));
    all.skip(watched).collect()
}

/// A tenth of the picture is the least that has to stay.
#[tokio::test]
async fn all_but_77_cells_can_be_not_watched() {
    let masks = FakeMasks::new(Ok(view()));
    let (app, admin, _) = app(Some(&masks));
    let most = json!({
        "revision": "4-7", "read_in_block": 90, "filter": true,
        "added": [], "removed": [], "locked": [], "not_watched": after(77),
    });
    let got = put(&app, &admin, most.to_string()).await;
    assert_eq!(got.0, StatusCode::OK, "{}", got.2);
    let edits = masks.edits();
    assert_eq!(edits[0].1.areas.cells(AreaMark::NotWatched).len(), 691);
}

#[tokio::test]
async fn a_body_may_be_16_kib_and_every_cell_fits() {
    assert_eq!(MAX_BODY, 16_384);
    let masks = FakeMasks::new(Ok(view()));
    let (app, admin, _) = app(Some(&masks));
    let all: Vec<_> = (0..24)
        .flat_map(|row| (0..32).map(move |column| [column, row]))
        .collect();
    let mut body = with("added", Some(json!(all)));
    for field in ["removed", "locked", "not_watched"] {
        let mut value: Value = serde_json::from_str(&body).unwrap();
        value[field] = json!([]);
        body = value.to_string();
    }
    assert!(body.len() < MAX_BODY / 2, "{}", body.len());
    body.push_str(&" ".repeat(MAX_BODY - body.len()));
    assert_eq!(put(&app, &admin, body.clone()).await.0, StatusCode::OK);
    assert_eq!(masks.edits().len(), 1);
    body.push(' ');
    let got = put(&app, &admin, body).await;
    assert_eq!(got.0, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(masks.edits().len(), 1);
}

#[tokio::test]
async fn a_body_that_is_not_json_and_an_id_that_is_none_are_refused() {
    let masks = FakeMasks::new(Ok(view()));
    let (app, admin, _) = app(Some(&masks));
    let mut text = request(Method::PUT, PATH, &admin.expose(), OK_BODY);
    let plain = header::HeaderValue::from_static("text/plain");
    text.headers_mut().insert(header::CONTENT_TYPE, plain);
    let got = send(&app, text).await;
    assert_eq!(got.0, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    for method in [Method::GET, Method::PUT] {
        let path = "/api/v1/cameras/Cam_A/motion-mask";
        let got = send(&app, request(method, path, &admin.expose(), OK_BODY)).await;
        assert_eq!(got.0, StatusCode::BAD_REQUEST);
    }
    assert_eq!((masks.edits().len(), masks.views().len()), (0, 0));
}

#[tokio::test]
async fn every_failure_has_its_own_answer_for_both_methods() {
    let again = Some("5".to_owned());
    let cases = [
        (MaskError::UnknownCamera, 404, None, "not_found"),
        (MaskError::Loading, 409, None, "loading"),
        (MaskError::AreasUnreadable, 409, None, "areas_unreadable"),
        (MaskError::OtherView, 409, None, "other_view"),
        (MaskError::Outdated, 409, None, "outdated"),
        (MaskError::Unavailable, 503, again, "unavailable"),
        (MaskError::NotKnownYet, 503, None, "not_known_yet"),
    ];
    for (failure, status, retry, code) in cases {
        let (app, admin, _) = app(Some(&FakeMasks::new(Err(failure))));
        let expected = (StatusCode::from_u16(status).unwrap(), retry, error(code));
        assert_eq!(put(&app, &admin, OK_BODY).await, expected);
        assert_eq!(get(&app, &admin).await, expected);
    }
}

#[tokio::test]
async fn without_the_port_both_say_unavailable() {
    let (app, admin, _) = app(None);
    let expected = (
        StatusCode::SERVICE_UNAVAILABLE,
        Some("5".to_owned()),
        error("unavailable"),
    );
    assert_eq!(get(&app, &admin).await, expected);
    assert_eq!(put(&app, &admin, OK_BODY).await, expected);
}

/// Adversary, #831: spellings that a lenient reader takes for something else.
#[tokio::test]
async fn hostile_spellings_of_a_body_change_nothing() {
    let masks = FakeMasks::new(Ok(view()));
    let (app, admin, _) = app(Some(&masks));
    let deep = |open: &str, close: &str| {
        let value = format!("{}{}", open.repeat(2000), close.repeat(2000));
        OK_BODY.replace("[[5,6]]", &value)
    };
    let bodies: Vec<Vec<u8>> = vec![
        format!("\u{feff}{OK_BODY}").into(),
        format!("\u{a0}{OK_BODY}").into(),
        format!("\u{c}{OK_BODY}").into(),
        format!("{OK_BODY}{OK_BODY}").into(),
        format!("{OK_BODY}\0").into(),
        OK_BODY.encode_utf16().flat_map(u16::to_le_bytes).collect(),
        OK_BODY.replace("4-7", "\u{1}").into(),
        [&b"{\"revision\":\""[..], &[0xff], &OK_BODY.as_bytes()[16..]].concat(),
        deep("[", "]").into(),
        deep("{\"a\":", "}").into(),
        OK_BODY.replace("90", "90.0").into(),
        OK_BODY.replace("90", "9e1").into(),
        OK_BODY.replace("90", "1e999").into(),
        OK_BODY.replace("90", "\"90\"").into(),
        OK_BODY.replace("false", "0").into(),
        OK_BODY.replace("[7,8]", "[7,8],").into(),
        OK_BODY.replace("[7,8]", "\"\\u0007\\b\"").into(),
        OK_BODY.replace("\"locked\"", "\"Locked\"").into(),
        OK_BODY.replace("\"locked\"", "\"added\"").into(),
        OK_BODY
            .replace("\"filter\"", "\"f\\u0069lter\":true,\"filter\"")
            .into(),
        OK_BODY.replace('}', ",\"rules\":{}}").into(),
    ];
    for body in bodies {
        let shown = String::from_utf8_lossy(&body[..body.len().min(60)]).into_owned();
        let got = put(&app, &admin, body).await;
        assert_eq!(got.0, StatusCode::BAD_REQUEST, "{shown}");
        assert_eq!(got.2, error("bad_request"), "{shown}");
    }
    assert_eq!(masks.edits(), []);
}

/// Adversary, #831.
#[tokio::test]
async fn other_methods_and_paths_change_nothing() {
    let masks = FakeMasks::new(Ok(view()));
    let (app, admin, _) = app(Some(&masks));
    for method in [Method::POST, Method::PATCH, Method::DELETE] {
        let got = send(&app, request(method, PATH, &admin.expose(), OK_BODY)).await;
        assert!(got.0.is_client_error(), "{}", got.0);
    }
    for path in [
        "/api/v1/cameras/cam-a/motion-mask/",
        "/api/v1/cameras//motion-mask",
    ] {
        let got = send(&app, request(Method::PUT, path, &admin.expose(), OK_BODY)).await;
        assert!(got.0.is_client_error(), "{path}: {}", got.0);
    }
    assert_eq!((masks.edits().len(), masks.views().len()), (0, 0));
}
