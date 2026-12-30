//! Tests of the event model: the kind and reason tables (TEST-9), the catalogue agreement (SEC-10)
//! and the `Event` invariants (one test per `EventError` variant, P6).

use super::*;
use crate::camera::CameraId;
use crate::catalogue::CatalogueEntry;
use crate::time::UnixMs;

fn t(ms: i64) -> UnixMs {
    UnixMs::new(946_684_800_000 + ms).unwrap()
}

/// The kind names the catalogue's `[[events]] kind` parser accepts, read from the parser itself:
/// serde's "unknown variant" error lists them. Independent of `EventKind::ALL`.
fn catalogue_kind_names() -> Vec<String> {
    let text = "vendor = \"Acme\"\nmodel = \"C1\"\nsupport = \"community\"\n\
                [[events]]\nkind = \"zzz-not-a-kind\"\nsource = \"cgi\"\nstatus = \"observed\"\n";
    let err = toml::from_str::<CatalogueEntry>(text)
        .unwrap_err()
        .to_string();
    let list = err
        .split("expected one of")
        .nth(1)
        .unwrap_or_else(|| panic!("serde error has no variant list: {err}"));
    let list = list.lines().next().unwrap();
    list.split('`')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

fn catalogue_accepts(name: &str) -> bool {
    let text = format!(
        "vendor = \"Acme\"\nmodel = \"C1\"\nsupport = \"community\"\n\
         [[events]]\nkind = \"{name}\"\nsource = \"cgi\"\nstatus = \"observed\"\n"
    );
    CatalogueEntry::from_toml_str(&text).is_ok()
}

/// The kinds ADR 0007 section 1 removes from the catalogue set.
const EXCLUDED: [&str; 1] = ["client_disconnect"];

#[test]
fn event_kind_set_equals_catalogue_set_minus_exclusions() {
    // Both directions over one predicate: what the catalogue parser accepts, less the ADR's
    // exclusions, is exactly what `is_event_kind` accepts, and the parser's own list equals `ALL`.
    let mut catalogue = catalogue_kind_names();
    catalogue.sort();
    let mut all: Vec<String> = EventKind::ALL
        .iter()
        .map(|k| k.as_str().to_owned())
        .collect();
    all.sort();
    assert_eq!(
        catalogue, all,
        "EventKind::ALL diverged from the catalogue parser"
    );

    let mut expected: Vec<&str> = catalogue
        .iter()
        .map(String::as_str)
        .filter(|n| !EXCLUDED.contains(n))
        .collect();
    expected.sort_unstable();
    let mut stored: Vec<&str> = EventKind::ALL
        .iter()
        .filter(|k| k.is_event_kind())
        .map(|k| k.as_str())
        .collect();
    stored.sort_unstable();
    assert_eq!(stored, expected);
    assert_eq!(stored.len(), 8);
}

#[test]
fn every_kind_round_trips_through_code_and_catalogue_spelling() {
    let mut codes = Vec::new();
    for k in EventKind::ALL {
        assert!(catalogue_accepts(k.as_str()), "{k:?}");
        assert_eq!(EventKind::from_name(k.as_str()), Some(k));
        match k.event_code() {
            Some(c) => {
                assert!(
                    (1..=8).contains(&c),
                    "{k:?} code {c} outside the CHECK range"
                );
                assert_eq!(EventKind::from_event_code(c), Some(k));
                codes.push(c);
            }
            None => assert_eq!(k.as_str(), "client_disconnect"),
        }
    }
    codes.sort_unstable();
    assert_eq!(
        codes,
        (1..=8).collect::<Vec<u8>>(),
        "codes are 1 to 8, each once"
    );
}

#[test]
fn kind_code_table_matches_the_adr() {
    let table = [
        (EventKind::Motion, 1),
        (EventKind::Person, 2),
        (EventKind::Vehicle, 3),
        (EventKind::Animal, 4),
        (EventKind::Intrusion, 5),
        (EventKind::LineCross, 6),
        (EventKind::Tamper, 7),
        (EventKind::SmartEvent, 8),
    ];
    for (k, c) in table {
        assert_eq!(k.event_code(), Some(c), "{k:?}");
    }
    assert_eq!(EventKind::ClientDisconnect.event_code(), None);
}

#[test]
fn unknown_codes_and_names_have_no_kind() {
    for c in [0u8, 9, 10, 255] {
        assert_eq!(EventKind::from_event_code(c), None, "{c}");
    }
    for n in [
        "",
        "Motion",
        " motion",
        "motion ",
        "motion\0",
        "dog_cat",
        "lineCross",
        "MOTION",
    ] {
        assert_eq!(EventKind::from_name(n), None, "{n:?}");
    }
}

#[test]
fn source_bits_match_the_adr() {
    assert_eq!(
        EventSource::ALL.map(EventSource::source_bit),
        [1, 2, 4, 8],
        "onvif 1, baichuan 2, cgi 4, analysis 8"
    );
    for s in EventSource::ALL {
        let text = format!(
            "vendor = \"Acme\"\nmodel = \"C1\"\nsupport = \"community\"\n\
             [[events]]\nkind = \"motion\"\nsource = \"{}\"\nstatus = \"observed\"\n",
            s.as_str()
        );
        // The catalogue says what a camera sends, and the analysis is ours.
        let is_of_a_camera = s != EventSource::Analysis;
        let entry = CatalogueEntry::from_toml_str(&text);
        assert_eq!(entry.is_ok(), is_of_a_camera, "{s:?}: {entry:?}");
    }
}

#[test]
fn sources_set_operations() {
    assert!(EventSources::EMPTY.is_empty());
    assert_eq!(EventSources::from_bits(0), None);
    assert_eq!(EventSources::from_bits(16), None, "no channel has it");
    assert_eq!(EventSources::from_bits(17), None);
    assert_eq!(EventSources::from_bits(255), None);
    for bits in 1..=15u8 {
        let s = EventSources::from_bits(bits).unwrap();
        assert_eq!(s.bits(), bits);
        for src in EventSource::ALL {
            assert_eq!(s.contains(src), bits & src.source_bit() != 0);
        }
        assert_eq!(s.is_only_analysis(), bits == 8);
        assert_eq!(
            s.iter().count(),
            usize::try_from(bits.count_ones()).unwrap()
        );
    }
    let u = EventSources::of(EventSource::Onvif).union(EventSources::of(EventSource::Cgi));
    assert_eq!(u.bits(), 5);
    assert_eq!(u.with(EventSource::Baichuan).bits(), 7);
    assert_eq!(
        u.with(EventSource::Onvif),
        u,
        "a union never shrinks and is idempotent"
    );
    assert_eq!(
        u.iter().collect::<Vec<_>>(),
        vec![EventSource::Onvif, EventSource::Cgi]
    );
}

#[test]
fn end_reason_table_matches_the_adr() {
    // (reason, code, name, truncated, recap_eligible) from ADR 0007 section 1 and ADR 0008 section 10.
    let table = [
        (EndReason::Stopped, 1u8, "stopped", false, true),
        (EndReason::MaxDuration, 2, "max_duration", true, true),
        (EndReason::SourceLost, 3, "source_lost", true, true),
        (EndReason::Restart, 4, "restart", true, false),
        (EndReason::Abandoned, 5, "abandoned", true, false),
    ];
    assert_eq!(table.len(), EndReason::ALL.len());
    for (r, code, name, truncated, recap) in table {
        assert!(EndReason::ALL.contains(&r), "{r:?} missing from ALL");
        assert_eq!(r.code(), code);
        assert_eq!(EndReason::from_code(code), Some(r));
        assert_eq!(r.as_str(), name);
        assert_eq!(r.truncated(), truncated, "{r:?}");
        assert_eq!(r.recap_eligible(), recap, "{r:?}");
    }
    for c in [0u8, 6, 255] {
        assert_eq!(EndReason::from_code(c), None);
    }
}

#[test]
fn every_end_reason_in_all_is_classified_by_the_table() {
    // `ALL` has exactly the five codes 1 to 5, so no variant escapes the table above.
    let mut codes: Vec<u8> = EndReason::ALL.iter().map(|r| r.code()).collect();
    codes.sort_unstable();
    assert_eq!(codes, vec![1, 2, 3, 4, 5]);
}

#[test]
fn event_id_bounds() {
    assert_eq!(EventId::new(0), Err(EventError::IdOutOfRange));
    assert_eq!(EventId::new(1).unwrap().get(), 1);
    let max = u64::try_from(i64::MAX).unwrap();
    assert_eq!(EventId::new(max).unwrap().as_i64(), Some(i64::MAX));
    assert_eq!(EventId::new(max + 1), Err(EventError::IdOutOfRange));
    assert_eq!(EventId::new(u64::MAX), Err(EventError::IdOutOfRange));
    assert_eq!(EventId::from_i64(0), None);
    assert_eq!(EventId::from_i64(-1), None);
    assert_eq!(EventId::from_i64(7).unwrap().get(), 7);
}

fn parts(end: EventEnd) -> EventParts {
    EventParts {
        id: EventId::new(1).unwrap(),
        camera: CameraId::new("cam-a").unwrap(),
        kind: EventKind::Motion,
        sources: EventSources::of(EventSource::Onvif),
        started_at: t(1000),
        end,
        updated_at: t(1000),
        verdict: crate::events::Verdict::None,
    }
}

#[test]
fn open_and_closed_events() {
    let open = Event::new(parts(EventEnd::Open)).unwrap();
    assert!(open.is_open());
    assert_eq!(open.ended_at(), None);
    assert_eq!(open.end_reason(), None);
    assert!(!open.truncated(), "an open event is not truncated");

    for r in EndReason::ALL {
        let e = Event::new(parts(EventEnd::Closed {
            at: t(2000),
            reason: r,
        }))
        .unwrap();
        assert!(!e.is_open());
        assert_eq!(e.ended_at(), Some(t(2000)));
        assert_eq!(e.end_reason(), Some(r));
        assert_eq!(e.truncated(), r != EndReason::Stopped, "{r:?}");
    }
}

#[test]
fn event_refuses_each_invalid_shape() {
    let mut p = parts(EventEnd::Open);
    p.kind = EventKind::ClientDisconnect;
    assert_eq!(Event::new(p), Err(EventError::NotAnEventKind));

    let mut p = parts(EventEnd::Open);
    p.sources = EventSources::EMPTY;
    assert_eq!(Event::new(p), Err(EventError::NoSources));
    for kind in EventKind::ALL {
        for verdict in [
            Verdict::Pending,
            Verdict::Real,
            Verdict::Filtered(FilterReason::Streak),
        ] {
            let p = EventParts {
                kind,
                verdict,
                ..parts(EventEnd::Open)
            };
            let got = Event::new(p).map(|e| e.verdict());
            match kind {
                EventKind::Motion => assert_eq!(got, Ok(verdict)),
                EventKind::ClientDisconnect => assert_eq!(got, Err(EventError::NotAnEventKind)),
                _ => assert_eq!(got, Err(EventError::VerdictOnOtherKind), "{kind:?}"),
            }
        }
    }

    let mut p = parts(EventEnd::Open);
    p.updated_at = t(999);
    assert_eq!(Event::new(p), Err(EventError::UpdatedBeforeStart));
    let mut p = parts(EventEnd::Open);
    p.updated_at = t(1000);
    assert!(Event::new(p).is_ok(), "updated == started is the boundary");

    let closed = |at| EventEnd::Closed {
        at,
        reason: EndReason::Stopped,
    };
    assert_eq!(
        Event::new(parts(closed(t(999)))),
        Err(EventError::EndedBeforeStart)
    );
    assert!(
        Event::new(parts(closed(t(1000)))).is_ok(),
        "zero length is allowed"
    );

    let max = 1000 + MAX_EVENT_DURATION_MS;
    assert!(
        Event::new(parts(closed(t(max)))).is_ok(),
        "exactly the maximum"
    );
    assert_eq!(
        Event::new(parts(closed(t(max + 1)))),
        Err(EventError::TooLong)
    );
}

#[test]
fn event_error_messages_name_the_rule() {
    for (e, text) in [
        (
            EventError::IdOutOfRange,
            "event id is outside 1 to i64::MAX",
        ),
        (EventError::NotAnEventKind, "kind is not an event kind"),
        (EventError::NoSources, "event has no sources"),
        (
            EventError::VerdictOnOtherKind,
            "kind cannot carry a verdict",
        ),
        (
            EventError::UpdatedBeforeStart,
            "event updated before it started",
        ),
        (
            EventError::EndedBeforeStart,
            "event ended before it started",
        ),
        (EventError::TooLong, "event is longer than 3600000 ms"),
    ] {
        assert_eq!(e.to_string(), text);
    }
}

#[test]
fn into_parts_round_trips() {
    let e = Event::new(parts(EventEnd::Open)).unwrap();
    assert_eq!(Event::new(e.clone().into_parts()), Ok(e));
}

#[test]
fn end_reason_all_is_complete_and_in_ordinal_order() {
    // `ordinal` is an exhaustive match: a new reason must get a position, and `ALL` must hold it there.
    assert_eq!(EndReason::ALL.len(), 5);
    for (i, r) in EndReason::ALL.iter().enumerate() {
        assert_eq!(r.ordinal(), i, "{r:?}");
    }
}
