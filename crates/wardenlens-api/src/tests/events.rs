//! `GET /api/v1/events` tests (#313): every query parameter over a table of good and bad values,
//! pagination by cursor, the `kind`-needs-`from`-and-`to` bound on the scan (at most seven days), the unavailable and failing
//! port, and the shape of an event. A fake port, no clock, no sockets.

#![expect(clippy::too_many_lines, reason = "test tables")]

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use serde_json::{Value, json};
use tower::ServiceExt as _;
use wardenlens_core::events::EventKind;

use super::events_fake::{FakeEvents, event};
use super::{FakeDirectory, FakeLister, FakeStatus, FakeStorage, FakeStore, body_string};
use crate::token::Token;
use crate::{EventSettings, LIMITS, build, with_events};

/// 2023-11-14T22:13:20Z.
const T0: i64 = 1_700_000_000_000;
const MIN: i64 = 60_000;

pub(crate) fn app(events: Option<&FakeEvents>) -> (Router, String) {
    let store = FakeStore::default();
    let token = Token::generate().unwrap();
    store.add(&token, false);
    let router = build(
        Arc::new(store),
        FakeDirectory::default(),
        FakeStatus::default(),
        FakeStorage::default(),
        FakeLister::default(),
        wardenlens_core::storage::MemorySegmentFiles::new(),
        LIMITS,
    );
    let router = match events {
        Some(e) => with_events(router, EventSettings::new(e.clone())),
        None => router,
    };
    (router, format!("Bearer {}", token.expose()))
}

pub(crate) async fn get(app: &Router, auth: &str, query: &str) -> (StatusCode, String) {
    let req = Request::builder()
        .uri(format!("/api/v1/events{query}"))
        .header(header::AUTHORIZATION, auth)
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    (resp.status(), body_string(resp).await)
}

pub(crate) fn ids(body: &str) -> Vec<u64> {
    let v: Value = serde_json::from_str(body).unwrap();
    v["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_u64().unwrap())
        .collect()
}

fn next_cursor(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).unwrap();
    v["next_cursor"].as_str().map(str::to_owned)
}

/// Five events: ids 1..=5, started `T0 + id minutes`; cam-a and cam-b, person and motion.
/// 1 cam-a person closed (ends T0+2m), 2 cam-b motion closed, 3 cam-a motion closed,
/// 4 cam-a person closed, 5 cam-a person open.
fn seeded() -> FakeEvents {
    let e = FakeEvents::new();
    e.store(event(
        1,
        "cam-a",
        EventKind::Person,
        T0 + MIN,
        Some(T0 + 2 * MIN),
    ));
    e.store(event(
        2,
        "cam-b",
        EventKind::Motion,
        T0 + 2 * MIN,
        Some(T0 + 3 * MIN),
    ));
    e.store(event(
        3,
        "cam-a",
        EventKind::Motion,
        T0 + 3 * MIN,
        Some(T0 + 4 * MIN),
    ));
    e.store(event(
        4,
        "cam-a",
        EventKind::Person,
        T0 + 4 * MIN,
        Some(T0 + 5 * MIN),
    ));
    e.store(event(5, "cam-a", EventKind::Person, T0 + 5 * MIN, None));
    e
}

#[tokio::test]
async fn every_filter_selects_what_the_adr_says() {
    let events = seeded();
    let (app, auth) = app(Some(&events));
    // (query, expected ids newest first)
    let rows: &[(&str, &[u64])] = &[
        ("", &[5, 4, 3, 2, 1]),
        ("?camera=cam-a", &[5, 4, 3, 1]),
        ("?camera=cam-b", &[2]),
        ("?camera=cam-zz", &[]),
        // `kind` always comes with `from` and `to`.
        (
            "?kind=person&from=2023-11-14T22:13:20Z&to=2023-11-14T22:19:20Z",
            &[5, 4, 1],
        ),
        (
            "?kind=motion&from=2023-11-14T22:13:20Z&to=2023-11-14T22:19:20Z",
            &[3, 2],
        ),
        (
            "?kind=tamper&from=2023-11-14T22:13:20Z&to=2023-11-14T22:19:20Z",
            &[],
        ),
        (
            "?camera=cam-a&kind=person&from=2023-11-14T22:13:20Z&to=2023-11-14T22:19:20Z",
            &[5, 4, 1],
        ),
        // The widest span: exactly seven days, and one millisecond under it.
        (
            "?kind=person&from=2023-11-14T22:13:20Z&to=2023-11-21T22:13:20Z",
            &[5, 4, 1],
        ),
        (
            "?kind=person&from=2023-11-14T22:13:20Z&to=2023-11-21T22:13:19.999Z",
            &[5, 4, 1],
        ),
        // A fraction finer than a millisecond rounds `from` up: 19.9995 is 20.000, so exactly
        // seven days.
        (
            "?kind=person&from=2023-11-14T22:13:19.9995Z&to=2023-11-21T22:13:20Z",
            &[5, 4, 1],
        ),
        // Sub-millisecond `to` rounds up: 3 starts at T0+3m = 22:16:20.000, so it is in
        // `to=22:16:20.0005Z` (= .001) and not in `to=22:16:20.000Z`.
        ("?to=2023-11-14T22:16:20.0005Z", &[3, 2, 1]),
        ("?to=2023-11-14T22:16:20Z", &[2, 1]),
        // Sub-millisecond `from` rounds up: 3 ends at 22:17:20.000; .0005 is .001, so 3 drops out.
        ("?from=2023-11-14T22:17:20.0005Z", &[5, 4]),
        ("?from=2023-11-14T22:17:20.0000Z", &[5, 4, 3]),
        // `from` = T0 + 4m: ends at or after it: 3 (ends +4m, inclusive), 4, 5 (open).
        ("?from=2023-11-14T22:17:20Z", &[5, 4, 3]),
        // One millisecond past 3's end: 3 drops out.
        ("?from=2023-11-14T22:17:20.001Z", &[5, 4]),
        // `to` = T0 + 3m: starts strictly before it: 1 and 2.
        ("?to=2023-11-14T22:16:20Z", &[2, 1]),
        // An event starting exactly at `to` is not selected.
        ("?to=2023-11-14T22:14:20Z", &[]),
        (
            "?from=2023-11-14T22:15:20Z&to=2023-11-14T22:17:20Z",
            &[3, 2, 1],
        ),
        // `from == to` is accepted.
        ("?from=2023-11-14T22:17:20Z&to=2023-11-14T22:17:20Z", &[3]),
        // An offset, `+` encoded.
        (
            "?from=2023-11-15T00:13:20%2B02:00&to=2023-11-14T22:14:30Z",
            &[1],
        ),
        ("?limit=2", &[5, 4]),
        ("?limit=1000", &[5, 4, 3, 2, 1]),
        ("?limit=1", &[5]),
        // Unknown parameters are ignored.
        ("?colour=red", &[5, 4, 3, 2, 1]),
    ];
    for (query, want) in rows {
        let (status, body) = get(&app, &auth, query).await;
        assert_eq!(status, StatusCode::OK, "{query}: {body}");
        assert_eq!(ids(&body), *want, "{query}");
    }
}

#[tokio::test]
async fn every_bad_parameter_is_400_with_the_json_error_and_never_reaches_the_store() {
    let events = seeded();
    let (app, auth) = app(Some(&events));
    let long_cursor = "a".repeat(257);
    let long_camera = "a".repeat(33);
    let rows: Vec<(&str, String)> = vec![
        // camera
        ("empty camera", "?camera=".into()),
        ("camera with a space", "?camera=cam%20a".into()),
        ("uppercase camera", "?camera=CAM".into()),
        ("traversal camera", "?camera=..%2Fx".into()),
        ("long camera", format!("?camera={long_camera}")),
        ("repeated camera", "?camera=cam-a&camera=cam-b".into()),
        // kind
        (
            "unknown kind",
            "?kind=ghost&from=2023-11-14T22:13:20Z".into(),
        ),
        (
            "uppercase kind",
            "?kind=Person&from=2023-11-14T22:13:20Z".into(),
        ),
        (
            "padded kind",
            "?kind=person%20&from=2023-11-14T22:13:20Z".into(),
        ),
        ("empty kind", "?kind=&from=2023-11-14T22:13:20Z".into()),
        (
            "not an event kind",
            "?kind=client_disconnect&from=2023-11-14T22:13:20Z".into(),
        ),
        (
            "two kinds",
            "?kind=person&kind=motion&from=2023-11-14T22:13:20Z".into(),
        ),
        // the bound on the scan (#427)
        ("kind without from", "?kind=person".into()),
        (
            "kind with only to",
            "?kind=person&to=2023-11-14T22:13:20Z".into(),
        ),
        (
            "kind with only from",
            "?kind=person&from=2023-11-14T22:13:20Z".into(),
        ),
        (
            "kind with a camera but no from",
            "?camera=cam-a&kind=motion".into(),
        ),
        (
            "kind with a camera and only from",
            "?camera=cam-a&kind=motion&from=2023-11-14T22:13:20Z".into(),
        ),
        (
            "kind span of seven days and one millisecond",
            "?kind=person&from=2023-11-14T22:13:20Z&to=2023-11-21T22:13:20.001Z".into(),
        ),
        (
            "kind span of seven days and a sub-millisecond rounded up",
            "?kind=person&from=2023-11-14T22:13:20Z&to=2023-11-21T22:13:20.0005Z".into(),
        ),
        (
            "kind span over seven days by a from rounded up the other way",
            "?kind=person&from=2023-11-14T22:13:19.9985Z&to=2023-11-21T22:13:20Z".into(),
        ),
        (
            "kind over the whole of time",
            "?kind=person&from=2000-01-01T00:00:00Z&to=2099-12-31T23:59:59Z".into(),
        ),
        (
            "kind with an inverted range",
            "?kind=person&from=2023-11-14T22:14:20Z&to=2023-11-14T22:13:20Z".into(),
        ),
        // from / to
        ("garbage from", "?from=yesterday".into()),
        ("date only from", "?from=2023-11-14".into()),
        ("empty from", "?from=".into()),
        ("garbage to", "?to=tomorrow".into()),
        ("leap second", "?from=2023-11-14T22:13:60Z".into()),
        ("month 13", "?from=2023-13-14T22:13:20Z".into()),
        ("bare plus offset", "?from=2023-11-14T22:13:20+02:00".into()),
        (
            "before the unix ms floor",
            "?from=1999-12-31T23:59:59Z".into(),
        ),
        (
            "after the unix ms ceiling",
            "?to=2100-01-01T00:00:00Z".into(),
        ),
        (
            "from after to",
            "?from=2023-11-14T22:14:20Z&to=2023-11-14T22:13:20Z".into(),
        ),
        (
            "repeated from",
            "?from=2023-11-14T22:13:20Z&from=2023-11-14T22:13:21Z".into(),
        ),
        // limit
        ("limit 0", "?limit=0".into()),
        ("limit 1001", "?limit=1001".into()),
        ("limit text", "?limit=abc".into()),
        ("limit negative", "?limit=-1".into()),
        ("limit empty", "?limit=".into()),
        ("limit exponent", "?limit=1e3".into()),
        ("limit signed", "?limit=%2B5".into()),
        ("limit huge", "?limit=99999999999999999999".into()),
        ("limit leading digits then text", "?limit=5x".into()),
        ("repeated limit", "?limit=1&limit=2".into()),
        // cursor
        ("empty cursor", "?cursor=".into()),
        ("long cursor", format!("?cursor={long_cursor}")),
        ("repeated cursor", "?cursor=c1&cursor=c2".into()),
        // show: the three names exactly
        ("empty show", "?show=".into()),
        ("uppercase show", "?show=Shown".into()),
        ("padded show", "?show=shown%20".into()),
        ("two in one show", "?show=shown,filtered".into()),
        ("a verdict as show", "?show=real".into()),
        ("another verdict as show", "?show=pending".into()),
        ("a reason as show", "?show=streak".into()),
        ("a boolean show", "?show=true".into()),
        ("a cursor version as show", "?show=e1".into()),
        ("a show that is not UTF-8", "?show=%FF".into()),
        ("a show with a NUL", "?show=all%00".into()),
        ("repeated show", "?show=all&show=all".into()),
    ];
    for (name, query) in &rows {
        let (status, body) = get(&app, &auth, query).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}: {query}: {body}");
        assert_eq!(body, r#"{"error":"bad_request"}"#, "{name}");
    }
    assert_eq!(
        events.calls().len(),
        0,
        "a refused query reached the store: {:?}",
        events.calls()
    );
    // A cursor the store refuses is also 400 (the store judges whether it issued it).
    let (status, body) = get(&app, &auth, "?cursor=zzz").await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::BAD_REQUEST, r#"{"error":"bad_request"}"#)
    );
    assert_eq!(events.calls().len(), 1);
}

#[tokio::test]
async fn a_kind_reaches_the_store_only_with_both_bounds_inside_the_span() {
    let events = seeded();
    let (app, auth) = app(Some(&events));
    for q in [
        "?kind=person",
        "?kind=person&from=2023-11-14T22:13:20Z",
        "?kind=person&to=2023-11-14T22:19:20Z",
        "?kind=person&from=2023-11-14T22:13:20Z&to=2023-11-21T22:13:20.001Z",
    ] {
        let (status, _) = get(&app, &auth, q).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{q}");
    }
    assert_eq!(events.calls().len(), 0);
    let (status, _) = get(
        &app,
        &auth,
        "?kind=person&from=2023-11-14T22:13:20Z&to=2023-11-21T22:13:20Z",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let calls = events.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].kinds(), [EventKind::Person]);
    assert_eq!(
        calls[0].from().map(wardenlens_core::time::UnixMs::as_i64),
        Some(T0)
    );
    assert_eq!(
        calls[0].to().map(wardenlens_core::time::UnixMs::as_i64),
        Some(T0 + crate::events::MAX_KIND_SPAN)
    );
}

#[tokio::test]
async fn a_cursor_replayed_with_another_filter_is_400() {
    let events = seeded();
    let (app, auth) = app(Some(&events));
    let (status, body) = get(&app, &auth, "?camera=cam-a&limit=1").await;
    assert_eq!(status, StatusCode::OK);
    let cursor = next_cursor(&body).expect("a second page");
    let (status, _) = get(
        &app,
        &auth,
        &format!("?camera=cam-a&limit=1&cursor={cursor}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = get(
        &app,
        &auth,
        &format!("?camera=cam-b&limit=1&cursor={cursor}"),
    )
    .await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::BAD_REQUEST, r#"{"error":"bad_request"}"#)
    );
}

#[tokio::test]
async fn pages_walk_the_whole_list_once_by_cursor() {
    let events = seeded();
    let (app, auth) = app(Some(&events));
    let mut seen = Vec::new();
    let mut query = "?limit=2".to_owned();
    let mut pages = 0;
    loop {
        let (status, body) = get(&app, &auth, &query).await;
        assert_eq!(status, StatusCode::OK);
        let page = ids(&body);
        assert!(page.len() <= 2);
        seen.extend(page);
        pages += 1;
        assert!(pages <= 3, "more pages than the list needs");
        match next_cursor(&body) {
            Some(c) => query = format!("?limit=2&cursor={c}"),
            None => break,
        }
    }
    assert_eq!(seen, [5, 4, 3, 2, 1]);
    assert_eq!(pages, 3);
    // An exactly full last page has no cursor.
    let (_, body) = get(&app, &auth, "?limit=5").await;
    assert_eq!(next_cursor(&body), None);
}

#[tokio::test]
async fn an_event_has_exactly_the_documented_fields_and_nothing_else() {
    let events = FakeEvents::new();
    events.store(event(7, "cam-a", EventKind::LineCross, T0, None));
    events.store(event(
        6,
        "cam-a",
        EventKind::Motion,
        T0 - 2 * MIN,
        Some(T0 - MIN),
    ));
    let (app, auth) = app(Some(&events));
    let (status, body) = get(&app, &auth, "").await;
    assert_eq!(status, StatusCode::OK);
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        v,
        json!({
            "events": [
                {"id": 7, "camera": "cam-a", "kind": "line_cross", "sources": ["onvif"],
                 "started_at": T0, "ended_at": null, "end_reason": null, "truncated": false,
                 "verdict": "none", "filter_reason": null},
                {"id": 6, "camera": "cam-a", "kind": "motion", "sources": ["onvif"],
                 "started_at": T0 - 2 * MIN, "ended_at": T0 - MIN, "end_reason": "stopped",
                 "truncated": false, "verdict": "none", "filter_reason": null}
            ],
            "next_cursor": null
        })
    );
}

#[tokio::test]
async fn without_the_events_port_a_valid_list_is_503_and_a_bad_one_still_400() {
    let (app, auth) = app(None);
    let (status, body) = get(&app, &auth, "").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body, r#"{"error":"unavailable"}"#);
    let (status, _) = get(&app, &auth, "?limit=0").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_failing_store_is_500_without_detail() {
    let events = seeded();
    events.fail_listing(true);
    let (app, auth) = app(Some(&events));
    let (status, body) = get(&app, &auth, "").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body, r#"{"error":"internal_error"}"#);
}

#[tokio::test]
async fn the_list_needs_a_credential_and_only_get_is_allowed() {
    let events = seeded();
    let (app, auth) = app(Some(&events));
    let anon = Request::builder()
        .uri("/api/v1/events")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(anon).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let post = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/events")
        .header(header::AUTHORIZATION, &auth)
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(post).await.unwrap();
    assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(events.calls().len(), 0);
}

/// The enums the schema declares for an event's kind, channels and end reason are the core's
/// (every kind but `client_disconnect`, which is never an event's kind), and `events-ws.schema.json`
/// declares the same ones.
#[tokio::test]
async fn the_schema_enums_are_the_cores_and_the_socket_schemas() {
    use wardenlens_core::events::{EndReason, EventSource, FilterReason, Verdict};
    let kinds: Vec<&str> = EventKind::ALL
        .iter()
        .filter(|k| **k != EventKind::ClientDisconnect)
        .map(|k| k.as_str())
        .collect();
    let sources: Vec<&str> = EventSource::ALL.iter().map(|s| s.as_str()).collect();
    let reasons: Vec<&str> = EndReason::ALL.iter().map(|r| r.as_str()).collect();
    // Every code a stored verdict can have; a filtered one needs a reason.
    let verdicts: Vec<&str> = (0..=u8::MAX)
        .filter_map(|c| Verdict::from_codes(c, None).or(Verdict::from_codes(c, Some(1))))
        .map(Verdict::as_str)
        .collect();
    let filter_reasons: Vec<&str> = FilterReason::ALL.iter().map(|r| r.as_str()).collect();
    let (app, auth) = app(None);
    let req = Request::builder()
        .uri("/api/v1/openapi.json")
        .header(header::AUTHORIZATION, &auth)
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let doc: Value = serde_json::from_str(&body_string(resp).await).unwrap();
    let dto = &doc["components"]["schemas"]["EventDto"];
    let names = |v: &Value| -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .filter_map(|x| x.as_str().map(str::to_owned))
            .collect()
    };
    assert_eq!(names(&dto["properties"]["kind"]["enum"]), kinds);
    assert_eq!(
        names(&dto["properties"]["sources"]["items"]["enum"]),
        sources
    );
    assert_eq!(names(&dto["properties"]["end_reason"]["enum"]), reasons);
    assert_eq!(names(&dto["properties"]["verdict"]["enum"]), verdicts);
    let reason = &dto["properties"]["filter_reason"];
    assert_eq!(names(&reason["enum"]), filter_reasons);
    assert_eq!(reason["enum"][0], Value::Null, "null is allowed");
    let required = names(&dto["required"]);
    for field in ["ended_at", "end_reason", "verdict", "filter_reason"] {
        assert!(required.iter().any(|r| r == field), "{field} not required");
    }
    assert!(
        names(&doc["components"]["schemas"]["EventList"]["required"])
            .iter()
            .any(|r| r == "next_cursor")
    );
    // The socket's schema file says the same.
    let file: Value = serde_json::from_str(include_str!("../../events-ws.schema.json")).unwrap();
    let record = &file["$defs"]["event_record"]["properties"];
    assert_eq!(record["kind"]["enum"], dto["properties"]["kind"]["enum"]);
    assert_eq!(
        record["sources"]["items"]["enum"],
        dto["properties"]["sources"]["items"]["enum"]
    );
    assert_eq!(
        record["end_reason"]["enum"],
        dto["properties"]["end_reason"]["enum"]
    );
    assert_eq!(
        record["verdict"]["enum"],
        dto["properties"]["verdict"]["enum"]
    );
    assert_eq!(record["filter_reason"]["enum"], reason["enum"]);
    assert_eq!(
        names(&file["$defs"]["event_record"]["required"]),
        required,
        "both schemas require the same fields"
    );
}
