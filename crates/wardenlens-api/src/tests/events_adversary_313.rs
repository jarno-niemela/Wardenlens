//! Adversarial tests for #313 (PR #588 at 273b5e9): the `kind`-needs-`from` bound on the scan,
//! the RFC 3339 range edges, encodings in every parameter, and the route's verbs. A fake port, no
//! clock, no sockets. Synthetic data only.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use tower::ServiceExt as _;
use wardenlens_core::events::EventKind;

use super::events::{app, get, ids};
use super::events_fake::{FakeEvents, event};

/// 2023-11-14T22:13:20Z.
const T0: i64 = 1_700_000_000_000;
const MIN: i64 = 60_000;

/// #427: the store filters on the kind only after it has walked the time range, so a `kind`
/// whose range starts at the floor of time walks the whole index exactly like a `kind` with no
/// `from`. Requiring `from` bounds nothing when any `from` is accepted: the floor of `UnixMs`
/// (2000-01-01) predates every row a real index holds.
#[tokio::test]
async fn a_kind_from_the_floor_of_time_is_refused_like_a_kind_without_from() {
    let events = FakeEvents::new();
    events.store(event(1, "cam-a", EventKind::Motion, T0, Some(T0 + MIN)));
    let (app, auth) = app(Some(&events));
    let rows = [
        "?kind=tamper&from=2000-01-01T00:00:00Z",
        "?kind=tamper&from=2000-01-01T00:00:00Z&to=2099-12-31T23:59:59Z",
        "?camera=cam-a&kind=tamper&from=2000-01-01T00:00:00Z",
    ];
    for q in rows {
        let (status, body) = get(&app, &auth, q).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{q}: a kind over the whole index reached the store ({body}); filters seen: {:?}",
            events.calls()
        );
    }
    assert!(events.calls().is_empty(), "{:?}", events.calls());
}

/// `to` is exclusive for an event's start: an event that starts at `T0` ms starts strictly before
/// `T0 + 0.5 ms`, so `to=...20.0005Z` must select it. Truncating `to` to whole ms drops it.
#[tokio::test]
async fn a_sub_millisecond_to_keeps_an_event_that_starts_in_that_millisecond() {
    let events = FakeEvents::new();
    events.store(event(1, "cam-a", EventKind::Motion, T0, Some(T0 + MIN)));
    let (app, auth) = app(Some(&events));
    let (status, body) = get(&app, &auth, "?to=2023-11-14T22:13:20.0005Z").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(ids(&body), [1], "an event starting before `to` was dropped");
}

/// Mirror of the above for `from`: an event that ended at `T0` ms ended before `T0 + 0.5 ms`, so
/// `from=...20.0005Z` must not select it (end inclusive, `ended_at >= from`).
#[tokio::test]
async fn a_sub_millisecond_from_drops_an_event_that_ended_in_the_millisecond_before() {
    let events = FakeEvents::new();
    events.store(event(1, "cam-a", EventKind::Motion, T0 - MIN, Some(T0)));
    let (app, auth) = app(Some(&events));
    let (status, body) = get(&app, &auth, "?from=2023-11-14T22:13:20.0005Z").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        ids(&body),
        Vec::<u64>::new(),
        "an event that ended before `from` was listed"
    );
}

/// Invalid UTF-8, NUL, CRLF, RTL and combining characters in every text parameter: a `400` with
/// the JSON error and nothing reaches the store; never a framework rejection.
#[tokio::test]
async fn hostile_encodings_in_every_parameter_are_a_json_400_and_never_reach_the_store() {
    let events = FakeEvents::new();
    let (app, auth) = app(Some(&events));
    let from = "from=2023-11-14T22:13:20Z";
    let hostile = [
        "%FF",
        "%C0%AF",
        "%00",
        "%0D%0A",
        "%E2%80%AE",
        "cam%CC%81",
        "%20",
        "+",
        "%EF%BB%BF",
    ];
    for h in hostile {
        for q in [
            format!("?camera={h}"),
            format!("?camera=cam-a{h}"),
            format!("?kind=person{h}&{from}"),
            format!("?kind={h}&{from}"),
            format!("?from={h}"),
            format!("?from=2023-11-14T22:13:20Z{h}"),
            format!("?to={h}"),
            format!("?limit={h}"),
            format!("?limit=5{h}"),
        ] {
            let (status, body) = get(&app, &auth, &q).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{q}: {body}");
            assert_eq!(body, r#"{"error":"bad_request"}"#, "{q}");
        }
    }
    assert!(events.calls().is_empty(), "{:?}", events.calls());
}

/// Parameter names are exact: a differently cased or padded name is an unknown parameter and is
/// ignored, so it can never turn into a filter of a different meaning.
#[tokio::test]
async fn near_miss_parameter_names_are_ignored_not_misread() {
    let events = FakeEvents::new();
    events.store(event(1, "cam-a", EventKind::Motion, T0, Some(T0 + MIN)));
    let (app, auth) = app(Some(&events));
    for q in [
        "?Kind=person",
        "?kind%20=person",
        "?KIND=tamper",
        "?Limit=0",
    ] {
        let (status, body) = get(&app, &auth, q).await;
        assert_eq!(status, StatusCode::OK, "{q}: {body}");
        assert_eq!(ids(&body), [1], "{q}");
    }
    for f in events.calls() {
        assert!(f.kinds().is_empty(), "{f:?}");
    }
}

/// Every boundary of `limit`: the extremes of the range are accepted, leading zeros within the
/// six-digit bound too, and nothing outside it.
#[tokio::test]
async fn limit_boundaries_and_leading_zeros() {
    let events = FakeEvents::new();
    for i in 1..=5_u64 {
        let s = T0 + i64::try_from(i).unwrap() * MIN;
        events.store(event(i, "cam-a", EventKind::Motion, s, Some(s + 1)));
    }
    let (app, auth) = app(Some(&events));
    for (q, want) in [
        ("?limit=1", Some(1)),
        ("?limit=1000", Some(5)),
        ("?limit=001", Some(1)),
        ("?limit=001000", Some(5)),
        ("?limit=001001", None),
        ("?limit=000000", None),
        ("?limit=18446744073709551617", None),
        ("?limit=%201", None),
        ("?limit=1%20", None),
        ("?limit=%D9%A1", None), // Arabic-Indic digit one
    ] {
        let (status, body) = get(&app, &auth, q).await;
        match want {
            Some(n) => {
                assert_eq!(status, StatusCode::OK, "{q}: {body}");
                assert_eq!(ids(&body).len(), n, "{q}");
            }
            None => assert_eq!(status, StatusCode::BAD_REQUEST, "{q}: {body}"),
        }
    }
}

/// The equal range `from == to` is accepted by the core filter; the route agrees with it and the
/// store sees exactly that instant.
#[tokio::test]
async fn an_equal_range_is_accepted_and_an_inverted_one_by_one_ms_is_not() {
    let events = FakeEvents::new();
    let (app, auth) = app(Some(&events));
    let (status, _) = get(
        &app,
        &auth,
        "?kind=person&from=2023-11-14T22:13:20Z&to=2023-11-14T22:13:20Z",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = get(
        &app,
        &auth,
        "?from=2023-11-14T22:13:20.001Z&to=2023-11-14T22:13:20Z",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // An offset that lands `from` after `to` in UTC is inverted even though the text sorts first.
    let (status, _) = get(
        &app,
        &auth,
        "?from=2023-11-14T22:13:20-01:00&to=2023-11-14T22:13:21Z",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(events.calls().len(), 1);
}

/// Only `GET` (and the `HEAD` axum derives from it) reaches the list: every write verb is refused
/// before the store, with or without a credential.
#[tokio::test]
async fn write_verbs_never_reach_the_store() {
    let events = FakeEvents::new();
    let (app, auth) = app(Some(&events));
    for m in [Method::PUT, Method::DELETE, Method::PATCH, Method::POST] {
        let req = Request::builder()
            .method(m.clone())
            .uri("/api/v1/events?limit=1")
            .header(header::AUTHORIZATION, &auth)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert!(resp.status().is_client_error(), "{m}: {}", resp.status());
    }
    assert!(events.calls().is_empty(), "{:?}", events.calls());
}
