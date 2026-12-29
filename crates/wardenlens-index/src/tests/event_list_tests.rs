//! `Index::list_events`, `get_event` and the event cursor (ticket #312, ADR 0007 section 8 "List
//! query"): order, filter edges at one millisecond, the open-row rule, page and row bounds, the
//! cursor's strict parsing, and a property test against a naive oracle.

use proptest::prelude::*;
use wardenlens_core::events::{
    EndReason, Event, EventCursor, EventFilter, EventKind, EventLimit, EventPage, EventShow,
    FilterReason, MAX_EVENT_LIMIT, Verdict,
};

use super::event_tests::*;
use super::verdict_tests::judged;
use super::*;
use crate::error::{CursorFault, IndexError};

const HOUR: i64 = 3_600_000;

fn limit(n: usize) -> EventLimit {
    EventLimit::new(n).unwrap()
}

fn filter(
    camera: Option<&str>,
    kinds: &[EventKind],
    from: Option<i64>,
    to: Option<i64>,
) -> EventFilter {
    EventFilter::new(camera.map(cam), kinds, from.map(ms), to.map(ms)).unwrap()
}

fn any() -> EventFilter {
    filter(None, &[], None, None)
}

fn ids(page: &EventPage) -> Vec<u64> {
    page.items.iter().map(|e| e.id().get()).collect()
}

/// Every page of a listing, as the client walks it: each page's items, until `next` is `None`.
fn walk(idx: &Index, f: &EventFilter, n: usize) -> Vec<Vec<Event>> {
    let mut pages = Vec::new();
    let mut cursor: Option<EventCursor> = None;
    for _ in 0..10_000 {
        let page = idx.list_events(f, limit(n), cursor.as_ref()).unwrap();
        assert!(page.items.len() <= n);
        pages.push(page.items.clone());
        match page.next {
            Some(c) => cursor = Some(c),
            None => return pages,
        }
    }
    panic!("a listing that never ends");
}

fn hex_of(text: &str) -> String {
    use std::fmt::Write as _;
    text.bytes().fold(String::new(), |mut acc, b| {
        let _ = write!(acc, "{b:02x}");
        acc
    })
}

fn token(text: &str) -> EventCursor {
    EventCursor::from_token(hex_of(text)).unwrap()
}

// ---- order, ties, pagination ------------------------------------------------------------------

#[test]
fn lists_newest_first_by_camera_kind_and_time() {
    let (_f, mut idx) = open_new();
    idx.apply_event(&tr(ev(
        1,
        "cam1",
        EventKind::Motion,
        T,
        Some((T + 10, EndReason::Stopped)),
    )))
    .unwrap();
    idx.apply_event(&tr(ev(
        2,
        "cam1",
        EventKind::Person,
        T + 100,
        Some((T + 110, EndReason::Stopped)),
    )))
    .unwrap();
    idx.apply_event(&tr(ev(3, "cam2", EventKind::Motion, T + 200, None)))
        .unwrap();
    idx.apply_event(&tr(ev(
        4,
        "cam1",
        EventKind::Motion,
        T + 300,
        Some((T + 310, EndReason::Stopped)),
    )))
    .unwrap();
    assert_eq!(
        ids(&idx.list_events(&any(), limit(10), None).unwrap()),
        [4, 3, 2, 1]
    );
    let f = filter(Some("cam1"), &[], None, None);
    assert_eq!(
        ids(&idx.list_events(&f, limit(10), None).unwrap()),
        [4, 2, 1]
    );
    let f = filter(Some("cam1"), &[EventKind::Motion], None, None);
    assert_eq!(ids(&idx.list_events(&f, limit(10), None).unwrap()), [4, 1]);
    let f = filter(
        None,
        &[EventKind::Person, EventKind::Motion],
        Some(T + 50),
        Some(T + 250),
    );
    assert_eq!(ids(&idx.list_events(&f, limit(10), None).unwrap()), [3, 2]);
    let f = filter(Some("nobody"), &[], None, None);
    assert_eq!(
        idx.list_events(&f, limit(10), None).unwrap(),
        EventPage::new(vec![], None)
    );
}

#[test]
fn equal_start_times_are_ordered_by_id_descending_and_stable_across_pages() {
    let (_f, mut idx) = open_new();
    for id in 1..=7u64 {
        idx.apply_event(&tr(closed(id, "cam1", T, T + 5))).unwrap(); // all start together
    }
    for f in [any(), filter(Some("cam1"), &[], None, None)] {
        let pages = walk(&idx, &f, 2);
        let flat: Vec<u64> = pages.iter().flatten().map(|e| e.id().get()).collect();
        assert_eq!(flat, [7, 6, 5, 4, 3, 2, 1]);
        assert_eq!(pages.iter().map(Vec::len).collect::<Vec<_>>(), [2, 2, 2, 1]);
    }
}

#[test]
fn an_event_inserted_between_pages_neither_repeats_nor_skips() {
    let (_f, mut idx) = open_new();
    for id in 1..=6u64 {
        idx.apply_event(&tr(closed(id, "cam1", T + n(id), T + n(id) + 5)))
            .unwrap();
    }
    let f = any();
    let p1 = idx.list_events(&f, limit(2), None).unwrap();
    assert_eq!(ids(&p1), [6, 5]);
    // New events start no earlier than the newest (also one tying with it, with a larger id).
    idx.apply_event(&tr(closed(7, "cam1", T + 6, T + 9)))
        .unwrap();
    idx.apply_event(&tr(closed(8, "cam1", T + 50, T + 60)))
        .unwrap();
    let p2 = idx.list_events(&f, limit(2), p1.next.as_ref()).unwrap();
    assert_eq!(ids(&p2), [4, 3]);
    let p3 = idx.list_events(&f, limit(2), p2.next.as_ref()).unwrap();
    assert_eq!(ids(&p3), [2, 1]);
    assert_eq!(p3.next, None);
}

#[test]
fn next_is_none_exactly_when_nothing_further_matches() {
    let (_f, mut idx) = open_new();
    for id in 1..=3u64 {
        idx.apply_event(&tr(closed(id, "cam1", T + n(id), T + n(id) + 1)))
            .unwrap();
    }
    assert!(
        idx.list_events(&any(), limit(2), None)
            .unwrap()
            .next
            .is_some()
    );
    assert!(
        idx.list_events(&any(), limit(3), None)
            .unwrap()
            .next
            .is_none(),
        "exactly full"
    );
    assert!(
        idx.list_events(&any(), limit(4), None)
            .unwrap()
            .next
            .is_none()
    );
    assert!(
        idx.list_events(&any(), limit(1), None)
            .unwrap()
            .next
            .is_some()
    );
}

#[test]
fn the_largest_page_is_1000_rows_and_the_1001st_is_the_next_page() {
    let (_f, idx) = open_new();
    bulk(
        &idx,
        "cam1",
        T,
        10,
        i64::try_from(MAX_EVENT_LIMIT).unwrap() + 1,
        false,
    );
    let page = idx
        .list_events(&any(), limit(MAX_EVENT_LIMIT), None)
        .unwrap();
    assert_eq!(page.items.len(), 1000);
    assert!(page.next.is_some());
    let page2 = idx
        .list_events(&any(), limit(MAX_EVENT_LIMIT), page.next.as_ref())
        .unwrap();
    assert_eq!(page2.items.len(), 1);
    assert!(page2.next.is_none());
    // Exactly 1000 rows: one page, no next.
    idx.conn
        .execute("DELETE FROM events WHERE id = 1001", [])
        .unwrap();
    let page = idx
        .list_events(&any(), limit(MAX_EVENT_LIMIT), None)
        .unwrap();
    assert_eq!((page.items.len(), page.next), (1000, None));
}

// ---- the filter's edges, at one millisecond ---------------------------------------------------

#[test]
fn from_is_inclusive_of_an_end_and_to_is_exclusive_of_a_start() {
    let (_f, mut idx) = open_new();
    let from = T + 10_000;
    let to = T + 20_000;
    // Ends at from - 1, from, from + 1.
    idx.apply_event(&tr(closed(1, "c", from - 100, from - 1)))
        .unwrap();
    idx.apply_event(&tr(closed(2, "c", from - 100, from)))
        .unwrap();
    idx.apply_event(&tr(closed(3, "c", from - 100, from + 1)))
        .unwrap();
    // Starts at to - 1, to, to + 1.
    idx.apply_event(&tr(closed(4, "c", to - 1, to + 5)))
        .unwrap();
    idx.apply_event(&tr(closed(5, "c", to, to + 5))).unwrap();
    idx.apply_event(&tr(closed(6, "c", to + 1, to + 5)))
        .unwrap();
    for camera in [Some("c"), None] {
        let f = filter(camera, &[], Some(from), Some(to));
        assert_eq!(
            ids(&idx.list_events(&f, limit(10), None).unwrap()),
            [4, 3, 2],
            "{camera:?}"
        );
        // The range [x, x): the events spanning x (starting before it, ending at or after it).
        let f = filter(camera, &[], Some(from), Some(from));
        assert_eq!(
            ids(&idx.list_events(&f, limit(10), None).unwrap()),
            [3, 2],
            "{camera:?}"
        );
    }
}

#[test]
fn a_closed_event_of_the_longest_length_that_overlaps_from_is_found_at_the_one_hour_bound() {
    let (_f, mut idx) = open_new();
    let from = T + 10 * HOUR;
    // Started exactly an hour before `from` and ended exactly at `from`: overlaps, at the bound.
    idx.apply_event(&tr(closed(1, "c", from - HOUR, from)))
        .unwrap();
    // One ms earlier cannot reach `from` (an event lasts at most an hour): not listed.
    idx.apply_event(&tr(closed(2, "c", from - HOUR - 1, from - 1)))
        .unwrap();
    // Starts at the bound, ends one ms short of `from`: not listed.
    idx.apply_event(&tr(closed(3, "c", from - HOUR, from - 1)))
        .unwrap();
    for camera in [Some("c"), None] {
        let f = filter(camera, &[], Some(from), None);
        assert_eq!(
            ids(&idx.list_events(&f, limit(10), None).unwrap()),
            [1],
            "{camera:?}"
        );
    }
}

#[test]
fn an_open_event_that_started_over_an_hour_before_from_is_listed() {
    // AC (#414): after a forward wall-clock step, or as a stale open row before recovery, an open
    // event can be any age; the one-hour start bound applies to closed rows only.
    let (_f, mut idx) = open_new();
    let from = T + 100 * HOUR;
    idx.apply_event(&tr(open(1, "c", from - HOUR - 1))).unwrap(); // just past the bound
    idx.apply_event(&tr(open(2, "c", from - 50 * HOUR)))
        .unwrap(); // far past it
    idx.apply_event(&tr(open(3, "c", from - HOUR))).unwrap(); // at the bound
    idx.apply_event(&tr(open(4, "other", from - 50 * HOUR)))
        .unwrap();
    idx.apply_event(&tr(closed(5, "c", from - 50 * HOUR, from - 50 * HOUR + 5)))
        .unwrap(); // closed, long gone
    for (camera, want) in [(Some("c"), vec![3u64, 1, 2]), (None, vec![3, 1, 2, 4])] {
        let f = filter(camera, &[], Some(from), None);
        let mut got = ids(&idx.list_events(&f, limit(10), None).unwrap());
        got.sort_unstable();
        let mut want = want;
        want.sort_unstable();
        assert_eq!(got, want, "{camera:?}");
    }
    // An open event that starts at `to` or later is not in the range.
    let f = filter(Some("c"), &[], None, Some(from - 50 * HOUR));
    assert_eq!(
        ids(&idx.list_events(&f, limit(10), None).unwrap()),
        Vec::<u64>::new()
    );
    let f = filter(Some("c"), &[], None, Some(from - 50 * HOUR + 1));
    assert_eq!(ids(&idx.list_events(&f, limit(10), None).unwrap()), [5, 2]);
    // And pages over old open rows and recent closed rows mix in one order.
    let f = filter(Some("c"), &[], Some(from), None);
    idx.apply_event(&tr(closed(6, "c", from + 5, from + 9)))
        .unwrap();
    let flat: Vec<u64> = walk(&idx, &f, 1)
        .iter()
        .flatten()
        .map(|e| e.id().get())
        .collect();
    assert_eq!(flat, [6, 3, 1, 2]);
}

#[test]
fn every_event_kind_filters_exactly_and_an_empty_kind_list_selects_all() {
    let (_f, mut idx) = open_new();
    let kinds: Vec<EventKind> = EventKind::ALL
        .into_iter()
        .filter(|k| k.is_event_kind())
        .collect();
    for (i, k) in kinds.iter().enumerate() {
        idx.apply_event(&tr(ev(
            i as u64 + 1,
            "c",
            *k,
            T + n(i),
            Some((T + n(i) + 1, EndReason::Stopped)),
        )))
        .unwrap();
    }
    assert_eq!(kinds.len(), 8);
    for (i, k) in kinds.iter().enumerate() {
        let f = filter(None, &[*k], None, None);
        assert_eq!(
            ids(&idx.list_events(&f, limit(10), None).unwrap()),
            [i as u64 + 1],
            "{k:?}"
        );
    }
    assert_eq!(
        idx.list_events(&any(), limit(10), None)
            .unwrap()
            .items
            .len(),
        8
    );
    let f = filter(None, &kinds, None, None);
    assert_eq!(idx.list_events(&f, limit(10), None).unwrap().items.len(), 8);
    let f = filter(None, &[kinds[0], kinds[7]], None, None);
    assert_eq!(ids(&idx.list_events(&f, limit(10), None).unwrap()), [8, 1]);
}

// ---- the cursor -------------------------------------------------------------------------------

fn cursor_filter() -> EventFilter {
    filter(
        Some("cam1"),
        &[EventKind::Motion, EventKind::Person],
        Some(T - 1),
        Some(T + 5),
    )
}

#[test]
fn the_cursor_carries_the_filter_fields_and_the_position_not_a_hash() {
    let (_f, mut idx) = open_new();
    for id in 1..=3u64 {
        idx.apply_event(&tr(closed(id, "cam1", T + n(id), T + n(id) + 1)))
            .unwrap();
    }
    let page = idx.list_events(&cursor_filter(), limit(1), None).unwrap();
    // Position (T + 3, id 3), kinds motion (1) and person (2) as the mask bits 2 and 4 = 6.
    let want = hex_of(&format!("e1:{}:3:6:{}:{}:cam1", T + 3, T - 1, T + 5));
    assert_eq!(page.next.unwrap().as_token(), want);
    // Stable across calls (a `DefaultHasher` is not stable across builds; this text is).
    let again = idx.list_events(&cursor_filter(), limit(1), None).unwrap();
    assert_eq!(again.next.unwrap().as_token(), want);
    // Absent fields are empty text.
    let page = idx.list_events(&any(), limit(1), None).unwrap();
    let all_kinds = 2 + 4 + 8 + 16 + 32 + 64 + 128 + 256;
    assert_eq!(
        page.next.unwrap().as_token(),
        hex_of(&format!("e1:{}:3:{all_kinds}:::", T + 3))
    );
}

#[test]
fn a_cursor_of_another_filter_is_wrong_filter_for_every_field() {
    let (_f, mut idx) = open_new();
    for id in 1..=3u64 {
        idx.apply_event(&tr(closed(id, "cam1", T + n(id), T + n(id) + 1)))
            .unwrap();
    }
    let base = cursor_filter();
    let cursor = idx
        .list_events(&base, limit(1), None)
        .unwrap()
        .next
        .unwrap();
    assert!(idx.list_events(&base, limit(1), Some(&cursor)).is_ok());
    let others = [
        filter(
            Some("cam2"),
            &[EventKind::Motion, EventKind::Person],
            Some(T - 1),
            Some(T + 5),
        ),
        filter(
            None,
            &[EventKind::Motion, EventKind::Person],
            Some(T - 1),
            Some(T + 5),
        ),
        filter(Some("cam1"), &[EventKind::Motion], Some(T - 1), Some(T + 5)),
        filter(
            Some("cam1"),
            &[EventKind::Motion, EventKind::Person, EventKind::Tamper],
            Some(T - 1),
            Some(T + 5),
        ),
        filter(Some("cam1"), &[], Some(T - 1), Some(T + 5)),
        filter(
            Some("cam1"),
            &[EventKind::Motion, EventKind::Person],
            Some(T),
            Some(T + 5),
        ),
        filter(
            Some("cam1"),
            &[EventKind::Motion, EventKind::Person],
            None,
            Some(T + 5),
        ),
        filter(
            Some("cam1"),
            &[EventKind::Motion, EventKind::Person],
            Some(T - 1),
            Some(T + 6),
        ),
        filter(
            Some("cam1"),
            &[EventKind::Motion, EventKind::Person],
            Some(T - 1),
            None,
        ),
    ];
    for (i, o) in others.iter().enumerate() {
        let err = idx.list_events(o, limit(1), Some(&cursor)).unwrap_err();
        assert!(
            matches!(err, IndexError::InvalidCursor(CursorFault::WrongFilter)),
            "{i}: {err:?}"
        );
    }
    // The same selection spelled with every kind listed is the same filter as no kinds.
    let all: Vec<EventKind> = EventKind::ALL
        .into_iter()
        .filter(|k| k.is_event_kind())
        .collect();
    let c = idx
        .list_events(&any(), limit(1), None)
        .unwrap()
        .next
        .unwrap();
    assert!(
        idx.list_events(&filter(None, &all, None, None), limit(1), Some(&c))
            .is_ok()
    );
}

#[test]
fn malformed_cursors_are_refused_strictly() {
    let (_f, mut idx) = open_new();
    idx.apply_event(&tr(closed(1, "cam1", T, T + 1))).unwrap();
    let f = filter(Some("cam1"), &[EventKind::Motion], Some(T - 1), Some(T + 5));
    let good = format!("e1:{}:1:2:{}:{}:cam1", T + 3, T - 1, T + 5);
    assert!(
        idx.list_events(&f, limit(1), Some(&token(&good))).is_ok(),
        "the baseline is accepted"
    );
    assert!(CameraId::new("bad id!").is_err());
    let t0 = T + 3;
    let texts: Vec<String> = vec![
        String::new(),
        "e1".into(),
        format!("e2:{t0}:1:2:{}:{}:cam1", T - 1, T + 5), // version
        format!("e1:{t0}:1:2:{}:{}", T - 1, T + 5),      // missing the camera field
        format!("e1:{t0}:1:2:{}:{}:cam1:extra:x", T - 1, T + 5).replace(":extra:x", "") + ":", // trailing separator
        format!("e1:+{t0}:1:2:{}:{}:cam1", T - 1, T + 5), // plus sign
        format!("e1:0{t0}:1:2:{}:{}:cam1", T - 1, T + 5), // leading zero
        format!("e1:{t0}:01:2:{}:{}:cam1", T - 1, T + 5),
        format!("e1:{t0}:1:002:{}:{}:cam1", T - 1, T + 5),
        format!("e1:{t0}:1:2:{}:{}:cam1", T - 1, T + 5)
            .replace(&(T - 1).to_string(), &format!("0{}", T - 1)),
        format!("e1:-0:1:2:{}:{}:cam1", T - 1, T + 5),
        format!("e1:{t0}:-1:2:{}:{}:cam1", T - 1, T + 5), // negative id
        format!("e1:{t0}:0:2:{}:{}:cam1", T - 1, T + 5),  // id 0
        format!("e1:{t0}:9223372036854775808:2:{}:{}:cam1", T - 1, T + 5), // id past i64
        format!("e1:{t0}:x:2:{}:{}:cam1", T - 1, T + 5),
        format!("e1:{}:1:2:{}:{}:cam1", 946_684_799_999_i64, T - 1, T + 5), // start before 2000
        format!("e1:{}:1:2:{}:{}:cam1", 4_102_444_800_000_i64, T - 1, T + 5), // start after 2099
        format!("e1:{t0}:1:2:5:{}:cam1", T + 5),                            // from before 2000
        format!("e1:{t0}:1:2:{}:abc:cam1", T - 1),
        format!("e1:{t0}:1:-2:{}:{}:cam1", T - 1, T + 5),
        format!("e1:{t0}:1:65536:{}:{}:cam1", T - 1, T + 5), // mask past u16
        format!("e1:{t0}:1:2:{}:{}:bad id!", T - 1, T + 5),
        format!("e1:{t0}:1:2:{}:{}:cam1:", T - 1, T + 5),
        format!("e1:{t0}:1:2:{}:{}: cam1", T - 1, T + 5),
        format!("v1:{}:1:cam1", T + 3), // a segment cursor
        "e1\u{0}".into(),
    ];
    for (i, text) in texts.iter().enumerate() {
        let err = idx
            .list_events(&f, limit(1), Some(&token(text)))
            .unwrap_err();
        assert!(
            matches!(err, IndexError::InvalidCursor(CursorFault::Malformed)),
            "{i} {text:?}: {err:?}"
        );
    }
    // Not hex at all, odd length, upper-case hex, non-UTF-8 bytes.
    let upper = hex_of(&good).to_uppercase();
    for raw in [
        "zz".to_owned(),
        "abc".to_owned(),
        "0g".to_owned(),
        upper,
        "fffe".to_owned(),
        "é".to_owned(),
    ] {
        let c = EventCursor::from_token(raw.clone()).unwrap();
        let err = idx.list_events(&f, limit(1), Some(&c)).unwrap_err();
        assert!(
            matches!(err, IndexError::InvalidCursor(CursorFault::Malformed)),
            "{raw:?}: {err:?}"
        );
    }
}

#[test]
fn no_proper_prefix_of_a_cursor_is_accepted_and_no_byte_flip_escapes_the_filter() {
    let (_f, mut idx) = open_new();
    for id in 1..=3u64 {
        idx.apply_event(&tr(closed(id, "cam1", T + n(id), T + n(id) + 1)))
            .unwrap();
    }
    let f = cursor_filter();
    let good = idx.list_events(&f, limit(1), None).unwrap().next.unwrap();
    for n in 0..good.as_token().len() {
        let c = EventCursor::from_token(good.as_token()[..n].to_owned()).unwrap();
        assert!(
            idx.list_events(&f, limit(1), Some(&c)).is_err(),
            "prefix {n}"
        );
    }
    // Every single-character substitution is refused, or is a cursor for this same filter: it may
    // name another position (a cursor is not authenticated, and any position is a legal one), but
    // it can never move the listing outside the filter.
    let bytes = good.as_token().as_bytes().to_vec();
    let mut refused = 0;
    for i in 0..bytes.len() {
        for repl in b"0123456789abcdef" {
            let mut b = bytes.clone();
            b[i] = *repl;
            let c = EventCursor::from_token(String::from_utf8(b).unwrap()).unwrap();
            match idx.list_events(&f, limit(3), Some(&c)) {
                Ok(page) => assert!(page.items.iter().all(|e| f.matches(e)), "flip at {i}"),
                Err(e) => {
                    refused += 1;
                    assert!(matches!(e, IndexError::InvalidCursor(_)), "{e:?}");
                }
            }
        }
    }
    assert!(
        refused > bytes.len(),
        "most substitutions are refused: {refused}"
    );
}

// ---- corrupt rows (a file edited outside SQLite) ----------------------------------------------

#[test]
fn a_stored_row_that_breaks_an_invariant_is_a_typed_corrupt_row_error() {
    let cases: &[(&str, &str, i64, &str)] = &[
        // (column list and values, field, ...) built below
        ("kind", "9", 0, "kind"),
        ("sources", "0", 0, "sources"),
        ("sources", "8", 0, "sources"), // the reserved bit no channel owns
        ("camera_id", "'bad id!'", 0, "camera_id"),
        ("end_reason", "9", 0, "end_reason"),
    ];
    for (column, value, _, field) in cases {
        let (_f, idx) = open_new();
        let mut base = [
            "1",
            "1",
            "1",
            "1700000000000",
            "1700000000100",
            "1",
            "1700000000100",
        ];
        let names = [
            "camera_id",
            "kind",
            "sources",
            "started_at_ms",
            "ended_at_ms",
            "end_reason",
            "updated_at_ms",
        ];
        base[0] = "'c'";
        let pos = names.iter().position(|n| n == column).unwrap();
        let mut vals = base;
        vals[pos] = value;
        // The schema's CHECKs refuse these; a file edited with checks off carries them.
        idx.conn
            .execute_batch("PRAGMA ignore_check_constraints = ON")
            .unwrap();
        idx.conn
            .execute_batch(&format!(
                "INSERT INTO events (id, camera_id, kind, sources, started_at_ms, ended_at_ms, end_reason, updated_at_ms) VALUES (5, {})",
                vals.join(", ")
            ))
            .unwrap();
        let expect = IndexError::CorruptRow { id: 5, field };
        let got = idx.get_event(eid(5)).unwrap_err();
        assert_eq!(
            format!("{got:?}"),
            format!("{expect:?}"),
            "get {column}={value}"
        );
        let listed = idx.list_events(&any(), limit(5), None);
        if *field == "kind" {
            // A kind outside 1 to 8 is in no kind mask, so the listing never selects the row.
            assert_eq!(listed.unwrap().items.len(), 0);
        } else {
            let got = listed.unwrap_err();
            assert_eq!(
                format!("{got:?}"),
                format!("{expect:?}"),
                "list {column}={value}"
            );
        }
    }
}

#[test]
fn a_stored_row_with_an_end_before_its_start_or_half_an_end_is_corrupt() {
    let rows = [
        // ended before started
        "(5, 'c', 1, 1, 1700000000000, 1699999999999, 1, 1700000000000)",
        // an end without a reason
        "(5, 'c', 1, 1, 1700000000000, 1700000000100, NULL, 1700000000100)",
        // a reason without an end
        "(5, 'c', 1, 1, 1700000000000, NULL, 1, 1700000000000)",
        // over an hour long
        "(5, 'c', 1, 1, 1700000000000, 1700007200000, 1, 1700007200000)",
        // updated before started
        "(5, 'c', 1, 1, 1700000000000, NULL, NULL, 1699999999999)",
        // started outside the schema's range
        "(5, 'c', 1, 1, 100, NULL, NULL, 100)",
    ];
    for row in rows {
        let (_f, idx) = open_new();
        idx.conn
            .execute_batch("PRAGMA ignore_check_constraints = ON")
            .unwrap();
        idx.conn
            .execute_batch(&format!(
                "INSERT INTO events (id, camera_id, kind, sources, started_at_ms, ended_at_ms, end_reason, updated_at_ms) VALUES {row}"
            ))
            .unwrap();
        let got = idx.get_event(eid(5)).unwrap_err();
        assert!(
            matches!(got, IndexError::CorruptRow { id: 5, .. }),
            "{row}: {got:?}"
        );
    }
}

// ---- the property test (P11, TEST-9) ----------------------------------------------------------

#[derive(Debug, Clone)]
struct Row {
    camera: usize,
    kind: usize,
    start_step: i64,
    dur: Option<i64>,
    /// Only a `motion` event takes it.
    verdict: Verdict,
}

fn verdict() -> impl Strategy<Value = Verdict> {
    prop_oneof![
        Just(Verdict::None),
        Just(Verdict::Pending),
        Just(Verdict::Real),
        proptest::sample::select(FilterReason::ALL.to_vec()).prop_map(Verdict::Filtered),
    ]
}

fn row() -> impl Strategy<Value = Row> {
    (
        0usize..2,
        // Half of the events are of the kind that has verdicts.
        prop_oneof![Just(0usize), 0usize..8],
        0i64..10,
        prop_oneof![
            Just(None),
            Just(Some(0)),
            Just(Some(1)),
            Just(Some(600_000)),
            Just(Some(HOUR)),
        ],
        verdict(),
    )
        .prop_map(|(camera, kind, start_step, dur, verdict)| Row {
            camera,
            kind,
            start_step,
            dur,
            verdict,
        })
}

const CAMS: [&str; 2] = ["cam-a", "cam-b"];

fn kinds() -> Vec<EventKind> {
    EventKind::ALL
        .into_iter()
        .filter(|k| k.is_event_kind())
        .collect()
}

/// Starts are steps of 700 s: many ties, and a span of two hours, past the one-hour bound.
fn start_of(step: i64) -> i64 {
    T + step * 700_000
}

fn build(rows: &[Row]) -> (Fixture, Index, Vec<Event>) {
    let (f, mut idx) = open_new();
    let mut events = Vec::new();
    let all = kinds();
    for (i, r) in rows.iter().enumerate() {
        let id = i as u64 + 1;
        let start = start_of(r.start_step);
        let e = ev(
            id,
            CAMS[r.camera],
            all[r.kind],
            start,
            r.dur.map(|d| (start + d, EndReason::Stopped)),
        );
        let e = if e.kind() == EventKind::Motion {
            judged(e, r.verdict)
        } else {
            e
        };
        events.push(e);
    }
    let batch: Vec<_> = events.iter().cloned().map(tr).collect();
    idx.apply_events(&batch).unwrap();
    (f, idx, events)
}

/// The oracle: the core filter's own semantics, sorted by `(started_at, id)` descending.
fn oracle(events: &[Event], f: &EventFilter) -> Vec<u64> {
    let mut m: Vec<&Event> = events.iter().filter(|e| f.matches(e)).collect();
    m.sort_by_key(|e| std::cmp::Reverse((e.started_at(), e.id())));
    m.iter().map(|e| e.id().get()).collect()
}

fn filter_strategy() -> impl Strategy<Value = (Option<usize>, Vec<usize>, Option<i64>, Option<i64>)>
{
    (
        proptest::option::of(0usize..2),
        proptest::collection::btree_set(0usize..8, 0..4).prop_map(|s| s.into_iter().collect()),
        proptest::option::of(-1i64..9),
        proptest::option::of(-1i64..9),
    )
}

fn make_filter(
    spec: &(Option<usize>, Vec<usize>, Option<i64>, Option<i64>),
) -> Option<EventFilter> {
    let all = kinds();
    let ks: Vec<EventKind> = spec.1.iter().map(|i| all[*i]).collect();
    // Range edges: whole steps, offset by one ms so edges that touch an event are exercised too.
    let from = spec
        .2
        .map(|s| start_of(s) + if s % 2 == 0 { 0 } else { -1 });
    let to = spec.3.map(|s| start_of(s) + i64::from(s % 2 != 0));
    EventFilter::new(spec.0.map(|c| cam(CAMS[c])), &ks, from.map(ms), to.map(ms)).ok()
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 120, failure_persistence: None, ..ProptestConfig::default() })]

    /// Every matching row exactly once, newest first, ties by id, whatever the page size.
    #[test]
    fn pagination_matches_the_naive_oracle(
        rows in proptest::collection::vec(row(), 0..30),
        spec in filter_strategy(),
        show in proptest::sample::select(EventShow::ALL.to_vec()),
        n in 1usize..8,
    ) {
        let Some(f) = make_filter(&spec) else { return Ok(()) };
        let f = f.with_show(show);
        let (_fx, idx, events) = build(&rows);
        let want = oracle(&events, &f);
        let pages = walk(&idx, &f, n);
        let flat: Vec<u64> = pages.iter().flatten().map(|e| e.id().get()).collect();
        prop_assert_eq!(&flat, &want);
        // Every page but the last is full; the last is not empty unless the whole listing is.
        for p in &pages[..pages.len() - 1] {
            prop_assert_eq!(p.len(), n);
        }
        prop_assert!(pages.last().is_some_and(|p| p.len() <= n));
        if want.is_empty() {
            prop_assert_eq!(pages.len(), 1);
        } else {
            prop_assert!(pages.last().is_some_and(|p| !p.is_empty()));
        }
    }

    /// Rows inserted between pages that start no earlier than the newest never repeat or skip.
    #[test]
    fn rows_inserted_between_pages_do_not_disturb_the_rest(
        rows in proptest::collection::vec(row(), 1..25),
        extra in proptest::collection::vec((0usize..2, 0usize..8), 1..5),
        show in proptest::sample::select(EventShow::ALL.to_vec()),
        n in 1usize..5,
    ) {
        let (_fx, mut idx, events) = build(&rows);
        let f = any().with_show(show);
        let p1 = idx.list_events(&f, limit(n), None).unwrap();
        let newest = events.iter().map(|e| e.started_at().as_i64()).max().unwrap();
        for (next_id, (c, k)) in (events.len() as u64 + 1..).zip(extra) {
            let e = ev(next_id, CAMS[c], kinds()[k], newest, None);
            idx.apply_event(&tr(e)).unwrap();
        }
        let mut seen: Vec<u64> = p1.items.iter().map(|e| e.id().get()).collect();
        let mut cursor = p1.next.clone();
        while let Some(c) = cursor {
            let page = idx.list_events(&f, limit(n), Some(&c)).unwrap();
            seen.extend(page.items.iter().map(|e| e.id().get()));
            cursor = page.next;
        }
        // The original rows, once each, in the original order.
        prop_assert_eq!(&seen, &oracle(&events, &f));
    }
}

/// The generators reach the branches the property is about (P7): ties, open rows older than the
/// hour bound, several pages.
#[test]
fn the_property_generators_reach_ties_old_open_rows_and_many_pages() {
    use proptest::strategy::{Strategy, ValueTree};
    use proptest::test_runner::TestRunner;
    let mut runner = TestRunner::deterministic();
    let (mut ties, mut old_open, mut multi, mut hidden) = (0, 0, 0, 0);
    for _ in 0..400 {
        let rows = proptest::collection::vec(row(), 0..30)
            .new_tree(&mut runner)
            .unwrap()
            .current();
        let spec = filter_strategy().new_tree(&mut runner).unwrap().current();
        let Some(f) = make_filter(&spec) else {
            continue;
        };
        let (_fx, idx, events) = build(&rows);
        let starts: Vec<i64> = events.iter().map(|e| e.started_at().as_i64()).collect();
        let mut sorted = starts.clone();
        sorted.sort_unstable();
        sorted.dedup();
        if sorted.len() < starts.len() {
            ties += 1;
        }
        if let Some(from) = f.from()
            && events.iter().any(|e| {
                e.is_open() && e.started_at().as_i64() < from.as_i64() - HOUR && f.matches(e)
            })
        {
            old_open += 1;
        }
        if walk(&idx, &f, 2).len() > 2 {
            multi += 1;
        }
        let (shown, filtered) = (EventShow::Shown, EventShow::Filtered);
        if [shown, filtered]
            .iter()
            .all(|show| !oracle(&events, &f.clone().with_show(*show)).is_empty())
        {
            hidden += 1;
        }
    }
    assert!(
        ties > 20 && old_open > 3 && multi > 20 && hidden > 20,
        "{ties} {old_open} {multi} {hidden}"
    );
}

/// The API refuses a `kind` unless `from` and `to` are given and at most seven days apart (#313),
/// because the store filters the kind per row after it has read the time range. This is the other
/// half: over that widest span a kind that never matches reads only rows whose start is inside
/// `[from - MAX_EVENT_DURATION_MS, to)`. Deterministic, no timing: SQLite's own counter of virtual
/// machine steps for the statement must be exactly the same with or without thousands of rows
/// outside that window, and no step may be a full scan.
#[test]
fn a_never_matching_kind_over_the_widest_span_reads_only_the_window() {
    use crate::sql;
    use rusqlite::{StatementStatus, params};
    use wardenlens_core::events::MAX_EVENT_DURATION_MS;

    const SPAN: i64 = 7 * 24 * HOUR;
    let from = 1_700_000_000_000_i64;
    let to = from + SPAN;
    let (_f, idx) = open_new();
    // Inside the window (and its one-hour margin before `from`): one row every ten minutes.
    bulk(
        &idx,
        "cam1",
        from - MAX_EVENT_DURATION_MS,
        600_000,
        (SPAN + MAX_EVENT_DURATION_MS) / 600_000,
        false,
    );
    let f = filter(None, &[EventKind::Tamper], Some(from), Some(to));
    let mask = i64::from(crate::cursor::kind_mask(&f));
    let bound = from - MAX_EVENT_DURATION_MS;
    let steps = |idx: &Index| -> (i32, i32) {
        let mut out = Vec::new();
        for (sql, args) in [
            (
                sql::LIST_EVENTS_ALL,
                params![bound, to, from, i64::MAX, i64::MAX, mask, 101_i64, 0_i64].to_vec(),
            ),
            (
                sql::LIST_EVENTS_CAMERA,
                params![
                    "cam1",
                    bound,
                    to,
                    from,
                    i64::MAX,
                    i64::MAX,
                    mask,
                    101_i64,
                    0_i64
                ]
                .to_vec(),
            ),
        ] {
            let mut stmt = idx.conn.prepare(sql.text()).unwrap();
            let mut rows = stmt.query(rusqlite::params_from_iter(args)).unwrap();
            // The kind never matches: no row comes back.
            assert!(rows.next().unwrap().is_none());
            drop(rows);
            out.push((
                stmt.get_status(StatementStatus::VmStep),
                stmt.get_status(StatementStatus::FullscanStep),
            ));
        }
        (out[0].0.max(out[1].0), out[0].1.max(out[1].1))
    };
    let (before, scans) = steps(&idx);
    assert!(before > 0);
    assert_eq!(scans, 0, "a full table scan");
    // Thousands of rows outside the window: before it and after it (outside the margin too).
    bulk(&idx, "cam1", from - 400 * 24 * HOUR, 600_000, 5_000, false);
    bulk(&idx, "cam1", to + HOUR, 600_000, 5_000, false);
    let (after, scans) = steps(&idx);
    assert_eq!(scans, 0, "a full table scan");
    // The scan ends at the first row past `to` and starts at the first row at `from` minus the
    // longest event, so the one row each side that stops it may cost a few steps; 10,000 rows
    // read would cost tens of thousands.
    assert!(
        after >= before && after - before <= 8,
        "rows outside [from - longest event, to) were read: {before} steps became {after}"
    );
}
