//! Adversarial tests for #307 round 2: the per-item ADR citations (AC 4), the overlap rule against
//! an interval oracle, and the filter's equality and hashing (cursor binding depends on them).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    reason = "adversarial test code"
)]

use std::hash::{DefaultHasher, Hash, Hasher};

use proptest::prelude::{ProptestConfig, prop_assert, prop_assert_eq, proptest};
use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    EndReason, Event, EventEnd, EventFilter, EventId, EventKind, EventParts, EventSource,
    EventSources,
};
use wardenlens_core::time::UnixMs;

const BASE: i64 = 946_684_800_000;

fn t(ms: i64) -> UnixMs {
    UnixMs::new(BASE + ms).unwrap()
}

fn cam(s: &str) -> CameraId {
    CameraId::new(s).unwrap()
}

fn ev(camera: &str, kind: EventKind, start: i64, end: Option<i64>) -> Event {
    Event::new(EventParts {
        id: EventId::new(1).unwrap(),
        camera: cam(camera),
        kind,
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

// ---------------------------------------------------------------- citations

/// Section numbers that exist as `### N.` headings in the ADR.
fn adr_sections(file: &str) -> Vec<u32> {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/adr/");
    let dir = std::fs::read_dir(&p).unwrap();
    let path = dir
        .map(|e| e.unwrap().path())
        .find(|p| p.file_name().unwrap().to_string_lossy().starts_with(file))
        .unwrap();
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter_map(|l| l.strip_prefix("### "))
        .filter_map(|l| l.split('.').next()?.parse().ok())
        .collect()
}

struct Item {
    file: String,
    line: usize,
    text: String,
    doc: String,
}

/// Every documented public item of `files`, including methods in `impl` blocks and the required
/// methods and associated types of public traits (they are public API: rustdoc lists them).
fn public_items(files: &[&str]) -> Vec<Item> {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut out = Vec::new();
    for f in files {
        let text = std::fs::read_to_string(src.join(f)).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        let mut in_trait = false;
        let mut in_tests = false;
        for (i, raw) in lines.iter().enumerate() {
            if raw.starts_with("mod tests") || raw.starts_with("#[cfg(test)]\nmod") {
                in_tests = true;
            }
            if raw.starts_with("pub trait ") {
                in_trait = true;
            } else if raw.starts_with('}') {
                in_trait = false;
            }
            if in_tests {
                continue;
            }
            let s = raw.trim_start();
            let public = [
                "pub struct ",
                "pub enum ",
                "pub trait ",
                "pub const ",
                "pub fn ",
                "pub type ",
            ]
            .iter()
            .any(|p| s.starts_with(p));
            let trait_member = in_trait
                && raw.starts_with("    ")
                && (s.starts_with("fn ") || s.starts_with("type "));
            if !(public || trait_member) {
                continue;
            }
            let mut doc = Vec::new();
            let mut j = i;
            while j > 0 {
                j -= 1;
                let l = lines[j].trim_start();
                if l.starts_with("#[") {
                    continue;
                }
                if let Some(d) = l.strip_prefix("///") {
                    doc.insert(0, d.trim().to_owned());
                    continue;
                }
                break;
            }
            out.push(Item {
                file: (*f).to_owned(),
                line: i + 1,
                text: s.to_owned(),
                doc: doc.join(" "),
            });
        }
    }
    out
}

/// The `(adr, section)` pairs a doc cites: "ADR 0007 section 8", "ADR 0007 sections 2 and 8",
/// "ADR 0007 section 8 ... and section 12", "(section 8)" counts only with an ADR named before it.
fn citations(doc: &str) -> Vec<(String, u32)> {
    let words: Vec<&str> = doc
        .split(|c: char| c.is_whitespace() || c == '(' || c == ')' || c == ',' || c == ';')
        .filter(|w| !w.is_empty())
        .collect();
    let mut out = Vec::new();
    let mut adr: Option<String> = None;
    let mut k = 0;
    while k < words.len() {
        if words[k] == "ADR" && k + 1 < words.len() {
            adr = Some(words[k + 1].to_owned());
        }
        if (words[k] == "section" || words[k] == "sections")
            && let Some(a) = &adr
        {
            let mut m = k + 1;
            while m < words.len() {
                let w = words[m].trim_end_matches('.').trim_end_matches(':');
                if let Ok(n) = w.parse::<u32>() {
                    out.push((a.clone(), n));
                } else if w != "and" {
                    break;
                }
                m += 1;
            }
        }
        k += 1;
    }
    out
}

const EVENT_FILES: [&str; 4] = [
    "events/model.rs",
    "events/filter.rs",
    "events/ports.rs",
    "events/signal.rs",
];

/// Every cited section exists in the cited ADR (no "section 13" of a 12-section ADR, no stale
/// number after an ADR renumbering).
#[test]
fn every_cited_adr_section_exists() {
    let adr7 = adr_sections("0007-");
    let adr8 = adr_sections("0008-");
    assert!(adr7.contains(&12) && adr8.contains(&10));
    let mut files = EVENT_FILES.to_vec();
    files.push("catalogue/entry.rs");
    files.push("events/mod.rs");
    let mut bad = Vec::new();
    for it in public_items(&files) {
        for (adr, n) in citations(&it.doc) {
            let ok = match adr.as_str() {
                "0007" => adr7.contains(&n),
                "0008" => adr8.contains(&n),
                _ => true,
            };
            if !ok {
                bad.push(format!("{}:{}: ADR {adr} section {n}", it.file, it.line));
            }
        }
    }
    assert!(bad.is_empty(), "{bad:?}");
}

/// The new catalogue API (`ALL`, `from_name`, `event_code`, `from_event_code`, `is_event_kind`,
/// the `EventSource` methods) cites ADR 0007 section 1, where the codes and the bitmask are defined.
#[test]
fn new_catalogue_items_cite_adr_0007_section_1() {
    let wanted = [
        "pub enum EventKind",
        "pub const ALL: [Self; 9]",
        "pub fn from_name",
        "pub const fn event_code",
        "pub fn from_event_code",
        "pub const fn is_event_kind",
        "pub enum EventSource",
        "pub const ALL: [Self; 4]",
        "pub const fn source_bit",
    ];
    let items = public_items(&["catalogue/entry.rs"]);
    for w in wanted {
        let it = items
            .iter()
            .find(|it| it.text.starts_with(w))
            .unwrap_or_else(|| panic!("{w} not found"));
        assert!(
            citations(&it.doc).contains(&("0007".to_owned(), 1)),
            "{w}: {}",
            it.doc
        );
    }
}

/// `recap_eligible` is ADR 0008 section 10's, not ADR 0007's.
#[test]
fn recap_eligible_cites_adr_0008_section_10() {
    let items = public_items(&["events/model.rs"]);
    let it = items
        .iter()
        .find(|it| it.text.starts_with("pub const fn recap_eligible"))
        .unwrap();
    assert!(
        citations(&it.doc).contains(&("0008".to_owned(), 10)),
        "{}",
        it.doc
    );
}

// ---------------------------------------------------------------- overlap rule against an oracle

/// The instants an event covers: `[start, end]`, end inclusive; an open event covers every instant
/// from its start on (bounded here by `horizon`).
fn covers(start: i64, end: Option<i64>, i: i64) -> bool {
    start <= i && end.is_none_or(|e| i <= e)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2048))]

    /// For a non-empty range, "overlaps [from, to)" means "covers some instant of [from, to)".
    /// The oracle enumerates instants, so it shares no formula with `matches`.
    #[test]
    fn non_empty_range_matches_exactly_when_some_instant_is_shared(
        start in 0i64..40,
        len in proptest::option::of(0i64..20),
        from in proptest::option::of(0i64..60),
        width in 1i64..30,
        open_to in proptest::bool::ANY,
    ) {
        let end = len.map(|l| start + l);
        let to = if open_to { None } else { Some(from.unwrap_or(0) + width) };
        let lo = from.unwrap_or(-1);
        let hi = to.unwrap_or(200);
        let oracle = (lo..hi).any(|i| covers(start, end, i));
        let f = EventFilter::new(None, &[], from.map(t), to.map(t)).unwrap();
        let e = ev("cam-a", EventKind::Motion, start, end);
        prop_assert_eq!(f.matches(&e), oracle, "start {} end {:?} from {:?} to {:?}", start, end, from, to);
    }

    /// Widening the range never drops an event; narrowing never adds one.
    #[test]
    fn widening_the_range_is_monotone(
        start in 0i64..40,
        len in proptest::option::of(0i64..20),
        from in 0i64..50,
        width in 0i64..20,
        grow_lo in 0i64..10,
        grow_hi in 0i64..10,
    ) {
        let end = len.map(|l| start + l);
        let e = ev("cam-a", EventKind::Motion, start, end);
        let narrow = EventFilter::new(None, &[], Some(t(from + 10)), Some(t(from + 10 + width))).unwrap();
        let wide = EventFilter::new(None, &[], Some(t(from + 10 - grow_lo)), Some(t(from + 10 + width + grow_hi))).unwrap();
        prop_assert!(!narrow.matches(&e) || wide.matches(&e));
        let unbounded = EventFilter::new(None, &[], None, None).unwrap();
        prop_assert!(unbounded.matches(&e));
    }

    /// Adding a kind to the filter never drops an event; the kind order never matters.
    #[test]
    fn kind_set_is_monotone_and_order_free(
        picks in proptest::collection::btree_set(0usize..8, 0..8),
        extra in 0usize..8,
        which in 0usize..8,
    ) {
        let kinds: Vec<EventKind> = EventKind::ALL.into_iter().filter(|k| k.is_event_kind()).collect();
        let base: Vec<EventKind> = picks.iter().map(|i| kinds[*i]).collect();
        let e = ev("cam-a", kinds[which], 0, Some(1));
        let f = EventFilter::new(None, &base, None, None).unwrap();
        let mut rev = base.clone();
        rev.reverse();
        let g = EventFilter::new(None, &rev, None, None).unwrap();
        prop_assert_eq!(&f, &g);
        prop_assert_eq!(hash(&f), hash(&g));
        if !base.contains(&kinds[extra]) && !base.is_empty() {
            let mut more = base.clone();
            more.push(kinds[extra]);
            let h = EventFilter::new(None, &more, None, None).unwrap();
            prop_assert!(!f.matches(&e) || h.matches(&e));
        }
    }
}

fn hash<T: Hash>(v: &T) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

/// `[x, x)` selects a subset of `[x, x + 1)`: an instant query never shows an event the 1 ms
/// window around it hides.
#[test]
fn instant_query_is_a_subset_of_the_one_ms_window() {
    for start in 0..20 {
        for end in [None, Some(start), Some(start + 1), Some(start + 5)] {
            let e = ev("cam-a", EventKind::Motion, start, end);
            for x in 0..30 {
                let instant = EventFilter::new(None, &[], Some(t(x)), Some(t(x))).unwrap();
                let window = EventFilter::new(None, &[], Some(t(x)), Some(t(x + 1))).unwrap();
                assert!(
                    !instant.matches(&e) || window.matches(&e),
                    "start {start} end {end:?} x {x}"
                );
            }
        }
    }
}

/// A filter naming one camera never selects another camera's event, including one whose id is a
/// prefix or differs only in case.
#[test]
fn camera_filter_is_exact() {
    let f = EventFilter::new(Some(cam("cam-a")), &[], None, None).unwrap();
    assert!(f.matches(&ev("cam-a", EventKind::Motion, 0, None)));
    for other in ["cam-ab", "cam", "CAM-A", "cam-b"] {
        if let Ok(c) = CameraId::new(other) {
            let _ = c;
            assert!(
                !f.matches(&ev(other, EventKind::Motion, 0, None)),
                "{other}"
            );
        }
    }
}
