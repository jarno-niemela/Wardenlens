//! Adversarial tests for the event model and ports (#307, ADR 0007 sections 1, 2, 8, 12).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    reason = "adversarial test code"
)]

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};

use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    EndReason, Event, EventCursor, EventEnd, EventError, EventFilter, EventFilterError, EventId,
    EventKind, EventLimit, EventParts, EventSource, EventSources, MAX_CURSOR_BYTES,
    MAX_EVENT_DURATION_MS, MAX_EVENT_LIMIT, parse_event_kind,
};
use wardenlens_core::time::UnixMs;

const BASE: i64 = 946_684_800_000;
const TOP: i64 = 4_102_444_799_999;

fn t(ms: i64) -> UnixMs {
    UnixMs::new(BASE + ms).unwrap()
}

fn cam(s: &str) -> CameraId {
    CameraId::new(s).unwrap()
}

fn ev(start: i64, end: Option<i64>) -> Event {
    Event::new(EventParts {
        id: EventId::new(1).unwrap(),
        camera: cam("cam-a"),
        kind: EventKind::Motion,
        sources: EventSources::of(EventSource::Onvif),
        started_at: t(start),
        end: end.map_or(EventEnd::Open, |e| EventEnd::Closed {
            at: t(e),
            reason: EndReason::Stopped,
        }),
        updated_at: t(end.unwrap_or(start)),
        verdict: wardenlens_core::events::Verdict::None,
    })
    .unwrap()
}

fn range(from: i64, to: i64) -> EventFilter {
    EventFilter::new(None, &[], Some(t(from)), Some(t(to))).unwrap()
}

// ---------------------------------------------------------------- filter refusals and caps

#[test]
fn filter_refusal_table_at_every_boundary() {
    // Inverted range by one millisecond, equal, and half-open ranges.
    assert_eq!(
        EventFilter::new(None, &[], Some(t(1)), Some(t(0))),
        Err(EventFilterError::InvertedRange)
    );
    assert_eq!(
        EventFilter::new(
            None,
            &[],
            Some(UnixMs::new(TOP).unwrap()),
            Some(UnixMs::new(BASE).unwrap())
        ),
        Err(EventFilterError::InvertedRange)
    );
    assert!(EventFilter::new(None, &[], Some(t(5)), Some(t(5))).is_ok());
    assert!(EventFilter::new(None, &[], Some(t(5)), None).is_ok());
    assert!(EventFilter::new(None, &[], None, Some(t(5))).is_ok());

    for (n, want) in [
        (0usize, Err(EventFilterError::LimitZero)),
        (1, Ok(1)),
        (DEFAULT_LIMIT, Ok(DEFAULT_LIMIT)),
        (MAX_EVENT_LIMIT, Ok(MAX_EVENT_LIMIT)),
        (MAX_EVENT_LIMIT + 1, Err(EventFilterError::LimitTooLarge)),
        (usize::MAX, Err(EventFilterError::LimitTooLarge)),
    ] {
        assert_eq!(EventLimit::new(n).map(EventLimit::get), want, "{n}");
    }
    assert_eq!(EventLimit::default().get(), DEFAULT_LIMIT);
}

const DEFAULT_LIMIT: usize = 100;

#[test]
fn unknown_kind_spellings_are_refused_without_folding() {
    let long = "m".repeat(1 << 20);
    for name in [
        "",
        " ",
        "motion\u{0}",
        "\u{0}motion",
        "mot\u{0}ion",
        "Motion",
        "MOTION",
        "mot\u{0456}on", // Cyrillic i
        "\u{FF4D}otion", // fullwidth m
        "motion\r\n",
        "\u{202E}motion",
        "motion\u{0301}",
        "line-cross",
        "linecross",
        "lineCross",
        "dog_cat",
        "animals",
        "client-disconnect",
        "1",
        "0",
        "%6Dotion",
        long.as_str(),
    ] {
        assert_eq!(
            parse_event_kind(name),
            Err(EventFilterError::UnknownKind),
            "{:?}",
            name.get(..20)
        );
    }
    assert_eq!(
        parse_event_kind("client_disconnect"),
        Err(EventFilterError::NotAnEventKind)
    );
    for k in EventKind::ALL {
        if k.is_event_kind() {
            assert_eq!(parse_event_kind(k.as_str()), Ok(k));
        }
    }
}

#[test]
fn filter_rejects_client_disconnect_and_duplicates_in_any_position() {
    assert_eq!(
        EventFilter::new(
            None,
            &[EventKind::Motion, EventKind::ClientDisconnect],
            None,
            None
        ),
        Err(EventFilterError::NotAnEventKind)
    );
    assert_eq!(
        EventFilter::new(
            None,
            &[
                EventKind::Motion,
                EventKind::Person,
                EventKind::Animal,
                EventKind::Motion
            ],
            None,
            None
        ),
        Err(EventFilterError::DuplicateKind)
    );
    // Every event kind at once is fine and equals the same set in reverse order.
    let all: Vec<EventKind> = EventKind::ALL
        .into_iter()
        .filter(|k| k.is_event_kind())
        .collect();
    let mut rev = all.clone();
    rev.reverse();
    let a = EventFilter::new(None, &all, None, None).unwrap();
    let b = EventFilter::new(None, &rev, None, None).unwrap();
    assert_eq!(a, b, "the kind set is a set: order must not matter");
    assert_eq!(
        hash(&a),
        hash(&b),
        "a cursor bound to a filter must not depend on kind order"
    );
}

fn hash<T: Hash>(v: &T) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

#[test]
fn cursor_length_cap_counts_bytes_not_chars() {
    let ok = "a".repeat(MAX_CURSOR_BYTES);
    assert!(EventCursor::from_token(ok.clone()).is_ok());
    assert_eq!(
        EventCursor::from_token(format!("{ok}a")),
        Err(EventFilterError::CursorTooLong)
    );
    // 255 ASCII bytes + a two-byte char = 257 bytes, 256 chars.
    let tricky = format!("{}\u{e9}", "a".repeat(MAX_CURSOR_BYTES - 1));
    assert_eq!(tricky.chars().count(), MAX_CURSOR_BYTES);
    assert_eq!(
        EventCursor::from_token(tricky),
        Err(EventFilterError::CursorTooLong)
    );
    let fits = format!("{}\u{e9}", "a".repeat(MAX_CURSOR_BYTES - 2));
    assert_eq!(
        EventCursor::from_token(fits.clone()).unwrap().as_token(),
        fits
    );
    assert!(
        EventCursor::from_token(String::new()).is_ok(),
        "content is the lister's job"
    );
}

#[test]
fn filter_error_messages_never_echo_the_input() {
    let secret = "zz-secret-kind";
    let e = parse_event_kind(secret).unwrap_err();
    assert!(!e.to_string().contains(secret));
    let e = EventCursor::from_token(format!("{secret}{}", "x".repeat(300))).unwrap_err();
    assert!(!e.to_string().contains(secret));
}

// ---------------------------------------------------------------- overlap rule

#[test]
fn overlap_rule_is_half_open_on_to_and_inclusive_on_event_end() {
    // [from, to) = [100, 200)
    let f = range(100, 200);
    let table = [
        (ev(50, Some(99)), false, "ends before from"),
        (ev(50, Some(100)), true, "ends exactly at from"),
        (ev(150, Some(160)), true, "inside"),
        (ev(199, Some(300)), true, "starts just before to"),
        (ev(200, Some(300)), false, "starts exactly at to"),
        (ev(50, None), true, "open event before the range"),
        (ev(200, None), false, "open event starting at to"),
        (ev(50, Some(300)), true, "spans the range"),
    ];
    for (e, want, why) in table {
        assert_eq!(f.matches(&e), want, "{why}");
    }
}

// ---------------------------------------------------------------- Event invariants

#[test]
fn event_at_the_wall_clock_edges() {
    let top = UnixMs::new(TOP).unwrap();
    let bottom = UnixMs::new(BASE).unwrap();
    let mk = |s: UnixMs, end: EventEnd, u: UnixMs| {
        Event::new(EventParts {
            id: EventId::new(u64::try_from(i64::MAX).unwrap()).unwrap(),
            camera: cam("a"),
            kind: EventKind::SmartEvent,
            sources: EventSources::from_bits(7).unwrap(),
            started_at: s,
            end,
            updated_at: u,
            verdict: wardenlens_core::events::Verdict::None,
        })
    };
    assert!(mk(top, EventEnd::Open, top).is_ok());
    assert!(
        mk(
            top,
            EventEnd::Closed {
                at: top,
                reason: EndReason::Abandoned
            },
            top
        )
        .is_ok()
    );
    assert_eq!(
        mk(
            bottom,
            EventEnd::Closed {
                at: top,
                reason: EndReason::Stopped
            },
            top
        ),
        Err(EventError::TooLong)
    );
    assert_eq!(
        mk(
            top,
            EventEnd::Closed {
                at: bottom,
                reason: EndReason::Stopped
            },
            top
        ),
        Err(EventError::EndedBeforeStart)
    );
    assert_eq!(
        mk(top, EventEnd::Open, bottom),
        Err(EventError::UpdatedBeforeStart)
    );
}

#[test]
fn every_kind_and_every_source_set_builds_or_refuses_by_the_one_predicate() {
    for k in EventKind::ALL {
        for bits in 0..=u8::MAX {
            let Some(sources) = EventSources::from_bits(bits) else {
                assert!(bits == 0 || bits > 15, "{bits}");
                continue;
            };
            let r = Event::new(EventParts {
                id: EventId::new(9).unwrap(),
                camera: cam("cam-a"),
                kind: k,
                sources,
                started_at: t(0),
                end: EventEnd::Open,
                updated_at: t(0),
                verdict: wardenlens_core::events::Verdict::None,
            });
            assert_eq!(r.is_ok(), k.is_event_kind(), "{k:?} {bits}");
            assert_eq!(
                parse_event_kind(k.as_str()).is_ok(),
                k.is_event_kind(),
                "Event::new and the filter must share the predicate"
            );
        }
    }
}

#[test]
fn into_parts_round_trips_every_end() {
    for r in EndReason::ALL {
        let e = ev(0, Some(MAX_EVENT_DURATION_MS));
        let mut p = e.into_parts();
        p.end = EventEnd::Closed {
            at: t(MAX_EVENT_DURATION_MS),
            reason: r,
        };
        let e = Event::new(p).unwrap();
        assert_eq!(Event::new(e.clone().into_parts()), Ok(e.clone()));
        assert_eq!(e.truncated(), r != EndReason::Stopped);
        assert_eq!(e.end_reason().unwrap().recap_eligible(), r.recap_eligible());
    }
}

// ---------------------------------------------------------------- tables (oracles)

#[test]
fn kind_code_and_name_are_bijections_over_every_input() {
    let mut names = HashSet::new();
    let mut codes = HashSet::new();
    for k in EventKind::ALL {
        assert!(names.insert(k.as_str()), "duplicate name {k:?}");
        if let Some(c) = k.event_code() {
            assert!(codes.insert(c), "duplicate code {k:?}");
        }
    }
    for c in 0..=u8::MAX {
        let naive = EventKind::ALL
            .into_iter()
            .find(|k| k.event_code() == Some(c));
        assert_eq!(EventKind::from_event_code(c), naive, "{c}");
        if let Some(k) = naive {
            assert!((1..=8).contains(&c), "ADR CHECK (kind BETWEEN 1 AND 8)");
            assert_eq!(k.event_code(), Some(c));
        }
    }
    assert_eq!(names.len(), 9);
    assert_eq!(codes.len(), 8);
}

#[test]
fn end_reason_codes_round_trip_for_every_byte() {
    for c in 0..=u8::MAX {
        match EndReason::from_code(c) {
            Some(r) => {
                assert!((1..=5).contains(&c));
                assert_eq!(r.code(), c);
            }
            None => assert!(c == 0 || c > 5),
        }
    }
    let names: HashSet<_> = EndReason::ALL.iter().map(|r| r.as_str()).collect();
    assert_eq!(names.len(), EndReason::ALL.len());
    let eligible: Vec<_> = EndReason::ALL
        .into_iter()
        .filter(|r| r.recap_eligible())
        .collect();
    assert_eq!(
        eligible,
        vec![
            EndReason::Stopped,
            EndReason::MaxDuration,
            EndReason::SourceLost
        ]
    );
}

#[test]
fn source_bits_fit_the_adr_check_and_round_trip() {
    for bits in 0..=u8::MAX {
        match EventSources::from_bits(bits) {
            Some(s) => {
                assert!((1..=15).contains(&bits), "CHECK (sources BETWEEN 1 AND 15)");
                assert_eq!(s.bits(), bits);
                let rebuilt = s.iter().fold(EventSources::EMPTY, EventSources::with);
                assert_eq!(rebuilt, s);
            }
            None => assert!(bits == 0 || bits & !15 != 0, "{bits}"),
        }
    }
    assert_eq!(EventSources::EMPTY.iter().count(), 0);
    assert_eq!(
        EventSources::EMPTY.union(EventSources::of(EventSource::Cgi)),
        EventSources::of(EventSource::Cgi)
    );
}

#[test]
fn event_id_conversions_agree_at_the_edges() {
    for n in [1i64, 2, i64::MAX - 1, i64::MAX] {
        let id = EventId::from_i64(n).unwrap();
        assert_eq!(id.as_i64(), Some(n));
    }
    for n in [0i64, -1, i64::MIN] {
        assert_eq!(EventId::from_i64(n), None);
    }
}

// ---------------------------------------------------------------- purity and docs

fn events_sources() -> Vec<(String, String)> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/events");
    let mut out = Vec::new();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let p = entry.unwrap().path();
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        if p.extension().is_some_and(|e| e == "rs") {
            out.push((name, std::fs::read_to_string(&p).unwrap()));
        }
    }
    out.sort();
    out
}

#[test]
fn events_module_is_pure_and_runtime_free() {
    let banned = [
        "std::fs",
        "std::net",
        "std::io",
        "std::thread",
        "std::process",
        "std::env",
        "SystemTime",
        "Instant",
        "tokio",
        "async_std",
        "unsafe",
        ".unwrap()",
        ".expect(",
        "panic!(",
    ];
    for (name, text) in events_sources() {
        if name.ends_with("_tests.rs") {
            continue;
        }
        for b in banned {
            assert!(!text.contains(b), "{name} contains {b}");
        }
    }
}

/// Ticket #307 AC: "Rustdoc on every public item with the ADR section it implements". Checks every
/// top-level public type, trait, const and free function in the events module.
#[test]
fn every_public_item_cites_its_adr_section() {
    let mut missing = Vec::new();
    for (name, text) in events_sources() {
        if name.ends_with("_tests.rs") || name == "mod.rs" {
            continue;
        }
        let lines: Vec<&str> = text.lines().collect();
        for (i, line) in lines.iter().enumerate() {
            let is_item = [
                "pub struct ",
                "pub enum ",
                "pub trait ",
                "pub const ",
                "pub fn ",
                "pub type ",
            ]
            .iter()
            .any(|p| line.starts_with(p));
            if !is_item {
                continue;
            }
            let mut doc = String::new();
            let mut j = i;
            while j > 0 {
                j -= 1;
                let l = lines[j].trim_start();
                if l.starts_with("#[") || l.starts_with("#![") {
                    continue;
                }
                if let Some(d) = l.strip_prefix("///") {
                    doc.insert_str(0, d);
                    continue;
                }
                break;
            }
            if !(doc.contains("ADR") || doc.contains("section")) {
                missing.push(format!("{name}: {}", line.trim()));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "{} public items cite no ADR section:\n{}",
        missing.len(),
        missing.join("\n")
    );
}
