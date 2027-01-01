//! `show` and the verdict fields of `GET /api/v1/events` (#821, ADR 0017 sections 6 and 8). A fake
//! port, no clock, no sockets. The values that `show` refuses are in the table of bad parameters
//! (`events::every_bad_parameter_is_400_with_the_json_error_and_never_reaches_the_store`).

use axum::http::StatusCode;
use serde_json::Value;
use wardenlens_core::events::{EventKind, EventShow};

use super::events::{app, get, ids};
use super::events_fake::{FakeEvents, VERDICTS, event, judged};

/// 2023-11-14T22:13:20Z.
const T0: i64 = 1_700_000_000_000;
const MIN: i64 = 60_000;
/// A range around every event of [`seeded`], as `kind` needs one.
const RANGE: &str = "from=2023-11-14T22:13:20Z&to=2023-11-14T23:13:20Z";

/// `n` minutes after [`T0`].
fn minute(n: u64) -> i64 {
    T0.saturating_add(i64::try_from(n).unwrap().saturating_mul(MIN))
}

/// The ids of the rows of [`VERDICTS`].
const IDS: [u64; 7] = [1, 2, 3, 4, 5, 6, 10];

/// Ids 1 to 6 and 10 are closed `motion` events of cam-a, one per row of [`VERDICTS`]; 7 is an open
/// filtered one and 8 an open pending one of cam-b, 9 an open `person` of cam-a.
fn seeded() -> FakeEvents {
    let events = FakeEvents::new();
    for (id, (verdict, ..)) in IDS.into_iter().zip(VERDICTS) {
        let start = minute(id);
        let e = event(
            id,
            "cam-a",
            EventKind::Motion,
            start,
            Some(start.saturating_add(1_000)),
        );
        events.store(judged(e, verdict));
    }
    for (id, (verdict, ..)) in [(7, VERDICTS[3]), (8, VERDICTS[1])] {
        let start = minute(id);
        let e = event(id, "cam-b", EventKind::Motion, start, None);
        events.store(judged(e, verdict));
    }
    events.store(event(9, "cam-a", EventKind::Person, minute(9), None));
    events
}

#[tokio::test]
async fn show_selects_shown_filtered_or_all_events_and_defaults_to_shown() {
    let events = seeded();
    let (app, auth) = app(Some(&events));
    let shown: &[u64] = &[9, 8, 3, 2, 1];
    let filtered: &[u64] = &[10, 7, 6, 5, 4];
    let motion = format!("kind=motion&{RANGE}");
    let rows: &[(String, EventShow, &[u64])] = &[
        (String::new(), EventShow::Shown, shown),
        ("show=shown".into(), EventShow::Shown, shown),
        ("show=filtered".into(), EventShow::Filtered, filtered),
        (
            "show=all".into(),
            EventShow::All,
            &[10, 9, 8, 7, 6, 5, 4, 3, 2, 1],
        ),
        // Together with the other filters.
        ("camera=cam-b".into(), EventShow::Shown, &[8]),
        (
            "camera=cam-b&show=filtered".into(),
            EventShow::Filtered,
            &[7],
        ),
        ("camera=cam-b&show=all".into(), EventShow::All, &[8, 7]),
        (motion.clone(), EventShow::Shown, &[8, 3, 2, 1]),
        (
            format!("{motion}&show=filtered"),
            EventShow::Filtered,
            filtered,
        ),
        (
            format!("kind=person&{RANGE}&show=filtered"),
            EventShow::Filtered,
            &[],
        ),
        // A name that is not exactly `show` is an unknown parameter.
        ("Show=filtered".into(), EventShow::Shown, shown),
    ];
    for (query, show, want) in rows {
        let (status, body) = get(&app, &auth, &format!("?{query}")).await;
        assert_eq!(status, StatusCode::OK, "{query}: {body}");
        assert_eq!(ids(&body), *want, "{query}");
        assert_eq!(events.calls().last().unwrap().show(), *show, "{query}");
    }
}

/// `show=filtered` is no way around the bound on the scan of a kind.
#[tokio::test]
async fn a_kind_needs_its_range_whatever_show_says() {
    let events = seeded();
    let (app, auth) = app(Some(&events));
    for show in ["shown", "filtered", "all"] {
        let (status, _) = get(&app, &auth, &format!("?kind=motion&show={show}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{show}");
    }
    assert_eq!(events.calls().len(), 0);
}

#[tokio::test]
async fn the_cursor_carries_the_choice_and_another_choice_is_400() {
    let events = seeded();
    let (app, auth) = app(Some(&events));
    // The first is the default, which is the same choice as `shown`.
    let choices = [
        ("limit=1", "shown"),
        ("limit=1&show=shown", "shown"),
        ("limit=1&show=filtered", "filtered"),
        ("limit=1&show=all", "all"),
    ];
    for (issued_for, issued) in choices {
        let (_, body) = get(&app, &auth, &format!("?{issued_for}")).await;
        let page: Value = serde_json::from_str(&body).unwrap();
        let cursor = page["next_cursor"].as_str().expect("a second page");
        for (replayed_with, replayed) in choices {
            let (status, body) =
                get(&app, &auth, &format!("?{replayed_with}&cursor={cursor}")).await;
            let want = if issued == replayed {
                StatusCode::OK
            } else {
                StatusCode::BAD_REQUEST
            };
            assert_eq!(status, want, "{issued_for} then {replayed_with}: {body}");
        }
    }
}

#[tokio::test]
async fn every_verdict_is_listed_under_its_name_with_the_reason_only_when_filtered() {
    let events = seeded();
    let (app, auth) = app(Some(&events));
    let (_, body) = get(&app, &auth, "?camera=cam-a&show=all").await;
    let page: Value = serde_json::from_str(&body).unwrap();
    let listed = page["events"].as_array().unwrap();
    for (id, (_, verdict, reason)) in IDS.into_iter().zip(VERDICTS) {
        let e = listed.iter().find(|e| e["id"] == id).unwrap();
        assert_eq!(e["verdict"], verdict, "{e}");
        assert_eq!(e["filter_reason"], Value::from(reason), "{e}");
    }
    // Another kind is never judged.
    let person = listed.iter().find(|e| e["id"] == 9).unwrap();
    assert_eq!(person["verdict"], "none");
    assert_eq!(person["filter_reason"], Value::Null);
}
