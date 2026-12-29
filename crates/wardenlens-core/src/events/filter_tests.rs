//! Tests of the list query: one refusal per `EventFilterError` variant (P6), the caps at -1, exact
//! and +1, and the overlap rule.

use super::*;
use crate::camera::CameraId;
use crate::time::UnixMs;

fn t(ms: i64) -> UnixMs {
    UnixMs::new(946_684_800_000 + ms).unwrap()
}

fn cam(s: &str) -> CameraId {
    CameraId::new(s).unwrap()
}

#[test]
fn filter_refuses_each_bad_input_with_its_own_variant() {
    // (name, result, expected) table over every variant that `EventFilter::new` and its helpers produce.
    let motion = EventKind::Motion;
    let cases: Vec<(&str, Result<(), EventFilterError>, EventFilterError)> = vec![
        (
            "inverted range",
            EventFilter::new(None, &[], Some(t(2)), Some(t(1))).map(drop),
            EventFilterError::InvertedRange,
        ),
        (
            "client_disconnect",
            EventFilter::new(None, &[EventKind::ClientDisconnect], None, None).map(drop),
            EventFilterError::NotAnEventKind,
        ),
        (
            "client_disconnect among valid kinds",
            EventFilter::new(None, &[motion, EventKind::ClientDisconnect], None, None).map(drop),
            EventFilterError::NotAnEventKind,
        ),
        (
            "duplicate",
            EventFilter::new(None, &[motion, EventKind::Person, motion], None, None).map(drop),
            EventFilterError::DuplicateKind,
        ),
        (
            "unknown name",
            parse_event_kind("dog_cat").map(drop),
            EventFilterError::UnknownKind,
        ),
        (
            "client_disconnect name",
            parse_event_kind("client_disconnect").map(drop),
            EventFilterError::NotAnEventKind,
        ),
        (
            "limit 0",
            EventLimit::new(0).map(drop),
            EventFilterError::LimitZero,
        ),
        (
            "limit 1001",
            EventLimit::new(1001).map(drop),
            EventFilterError::LimitTooLarge,
        ),
        (
            "limit usize::MAX",
            EventLimit::new(usize::MAX).map(drop),
            EventFilterError::LimitTooLarge,
        ),
        (
            "cursor 257 bytes",
            EventCursor::from_token("a".repeat(257)).map(drop),
            EventFilterError::CursorTooLong,
        ),
    ];
    for (name, got, want) in cases {
        assert_eq!(got, Err(want), "{name}");
    }
}

#[test]
fn caps_accept_the_exact_boundary() {
    assert_eq!(EventLimit::new(1).unwrap().get(), 1);
    assert_eq!(EventLimit::new(1000).unwrap().get(), 1000);
    assert_eq!(MAX_EVENT_LIMIT, 1000);
    assert_eq!(EventLimit::default().get(), 100);
    assert!(EventCursor::from_token("a".repeat(256)).is_ok());
    assert!(
        EventCursor::from_token(String::new()).is_ok(),
        "emptiness is the lister's call"
    );
    assert_eq!(MAX_CURSOR_BYTES, 256);
    assert!(
        EventFilter::new(None, &[], Some(t(5)), Some(t(5))).is_ok(),
        "from == to"
    );
    assert!(EventFilter::new(None, &[], Some(t(5)), Some(t(6))).is_ok());
}

#[test]
fn parse_event_kind_accepts_exactly_the_eight_event_kinds() {
    for k in EventKind::ALL {
        let got = parse_event_kind(k.as_str());
        if k.is_event_kind() {
            assert_eq!(got, Ok(k));
        } else {
            assert_eq!(got, Err(EventFilterError::NotAnEventKind));
        }
    }
    for hostile in [
        "",
        "Motion",
        "motion ",
        "motion\0",
        "mot\u{200b}ion",
        "%00",
        &"m".repeat(10_000),
    ] {
        assert_eq!(
            parse_event_kind(hostile),
            Err(EventFilterError::UnknownKind)
        );
    }
}

#[test]
fn error_messages_do_not_echo_input() {
    for (e, text) in [
        (
            EventFilterError::InvertedRange,
            "range start is after its end",
        ),
        (EventFilterError::LimitZero, "limit is 0"),
        (EventFilterError::LimitTooLarge, "limit is above 1000"),
        (EventFilterError::UnknownKind, "unknown event kind"),
        (
            EventFilterError::NotAnEventKind,
            "kind is not an event kind",
        ),
        (EventFilterError::DuplicateKind, "duplicate event kind"),
        (
            EventFilterError::CursorTooLong,
            "cursor is longer than 256 bytes",
        ),
    ] {
        assert_eq!(e.to_string(), text);
    }
}

fn ev(id: u64, camera: &str, kind: EventKind, start: i64, end: Option<i64>) -> Event {
    Event::new(EventParts {
        id: EventId::new(id).unwrap(),
        camera: cam(camera),
        kind,
        sources: EventSources::of(EventSource::Cgi),
        started_at: t(start),
        end: end.map_or(EventEnd::Open, |e| EventEnd::Closed {
            at: t(e),
            reason: EndReason::Stopped,
        }),
        updated_at: t(end.unwrap_or(start).max(start)),
        verdict: crate::events::Verdict::None,
    })
    .unwrap()
}

#[test]
fn overlap_rule_at_every_boundary() {
    // Closed event [100, 200]; filter [from, to).
    let e = ev(1, "cam-a", EventKind::Motion, 100, Some(200));
    let f = |from: Option<i64>, to: Option<i64>| {
        EventFilter::new(None, &[], from.map(t), to.map(t))
            .unwrap()
            .matches(&e)
    };
    assert!(f(None, None));
    assert!(f(Some(200), None), "ends exactly at from: still selected");
    assert!(!f(Some(201), None), "ended before from");
    assert!(f(None, Some(101)), "starts before to");
    assert!(
        !f(None, Some(100)),
        "starts exactly at to: excluded (half-open)"
    );
    assert!(!f(None, Some(99)));
    assert!(f(Some(150), Some(160)), "inside");
    assert!(f(Some(0), Some(1000)), "contains");

    // An open event overlaps everything after its start.
    let open = ev(2, "cam-a", EventKind::Motion, 100, None);
    let g = |from: i64, to: Option<i64>| {
        EventFilter::new(None, &[], Some(t(from)), to.map(t))
            .unwrap()
            .matches(&open)
    };
    assert!(g(1_000_000, None));
    assert!(g(1_000_000, Some(2_000_000)));
    assert!(!g(0, Some(100)));
}

#[test]
fn camera_and_kind_selection() {
    let e = ev(1, "cam-a", EventKind::Person, 1, Some(2));
    let m = |c: Option<&str>, k: &[EventKind]| {
        EventFilter::new(c.map(cam), k, None, None)
            .unwrap()
            .matches(&e)
    };
    assert!(m(None, &[]));
    assert!(m(Some("cam-a"), &[]));
    assert!(!m(Some("cam-b"), &[]));
    assert!(m(None, &[EventKind::Person]));
    assert!(m(None, &[EventKind::Motion, EventKind::Person]));
    assert!(!m(None, &[EventKind::Motion]));
    let f = EventFilter::new(None, &[EventKind::Tamper, EventKind::Motion], None, None).unwrap();
    assert_eq!(
        f.kinds(),
        &[EventKind::Motion, EventKind::Tamper],
        "sorted, so equal filters compare equal"
    );
}

#[test]
fn from_equal_to_selects_events_spanning_the_instant_but_not_one_starting_at_it() {
    // Documented on `EventFilter`: [x, x) is empty but an event's end is inclusive, so a closed
    // event with started < x <= ended and an open one with started < x are selected; one starting at
    // exactly x is not (`started_at < to` fails), nor is one that ended before x.
    let f = EventFilter::new(None, &[], Some(t(100)), Some(t(100))).unwrap();
    let table = [
        (
            ev(1, "cam-a", EventKind::Motion, 50, Some(150)),
            true,
            "closed, spans x",
        ),
        (
            ev(2, "cam-a", EventKind::Motion, 50, Some(100)),
            true,
            "closed, ends exactly at x",
        ),
        (
            ev(3, "cam-a", EventKind::Motion, 50, Some(99)),
            false,
            "closed, ended before x",
        ),
        (
            ev(4, "cam-a", EventKind::Motion, 50, None),
            true,
            "open, started before x",
        ),
        (
            ev(5, "cam-a", EventKind::Motion, 99, None),
            true,
            "open, started 1 ms before x",
        ),
        (
            ev(6, "cam-a", EventKind::Motion, 100, None),
            false,
            "open, starts exactly at x",
        ),
        (
            ev(7, "cam-a", EventKind::Motion, 100, Some(150)),
            false,
            "closed, starts exactly at x",
        ),
    ];
    for (e, want, why) in table {
        assert_eq!(f.matches(&e), want, "{why}");
    }
}

/// Every choice against every verdict, and a new filter selects them all, as before verdicts.
#[test]
fn the_choice_of_verdicts_selects_all_or_only_or_none_of_the_filtered_events() {
    let event = |verdict| {
        Event::new(EventParts {
            id: EventId::new(1).unwrap(),
            camera: cam("cam"),
            kind: EventKind::Motion,
            sources: EventSources::of(EventSource::Onvif),
            started_at: t(5),
            end: EventEnd::Open,
            updated_at: t(5),
            verdict,
        })
        .unwrap()
    };
    let filter = EventFilter::new(None, &[], None, Some(t(9))).unwrap();
    assert_eq!(filter.show(), EventShow::All);
    let shown = [Verdict::None, Verdict::Pending, Verdict::Real].map(|v| (v, false));
    let filtered = FilterReason::ALL.map(|r| (Verdict::Filtered(r), true));
    for (verdict, is_filtered) in shown.into_iter().chain(filtered) {
        for (show, want) in [
            (EventShow::All, true),
            (EventShow::Shown, !is_filtered),
            (EventShow::Filtered, is_filtered),
        ] {
            let f = filter.clone().with_show(show);
            assert_eq!(f.show(), show);
            assert_eq!(f.to(), filter.to(), "the rest of the filter stays");
            assert_eq!(f.matches(&event(verdict)), want, "{show:?} {verdict:?}");
        }
    }
}
