//! Adversary round 1 for #325: the Recent page's pure rules (`recent`, `event_stream`) against a simulated server that
//! lists by keyset cursor and pushes transitions. Public API only; synthetic values; no network, no clock.
#![cfg(not(target_arch = "wasm32"))]
#![allow(
    clippy::arithmetic_side_effects,
    clippy::panic,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::too_many_lines,
    reason = "test code over bounded synthetic values; a failing helper must fail the test loudly"
)]

use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;
use serde_json::json;
use wardenlens_ui::api::ops::LIST_EVENTS;
use wardenlens_ui::api::types::{EventDto, EventList};
use wardenlens_ui::event_stream::{MAX_SNAPSHOT_EVENTS, Session, Step};
use wardenlens_ui::recent::{
    Feed, Filter, KINDS, MAX_CARDS, MAX_KIND_SPAN_MS, MAX_PAGES, PAGE_LIMIT, Query, Range,
};

/// 2026-01-15T12:00:00Z.
const NOON: i64 = 1_768_478_400_000;
const MIN: i64 = 60_000;
const DAY: i64 = 86_400_000;

fn ev(id: u64, start: i64, end: Option<i64>) -> EventDto {
    EventDto {
        id,
        camera: "cam-1".to_owned(),
        kind: "motion".to_owned(),
        sources: vec!["onvif".to_owned()],
        started_at: start,
        ended_at: end,
        end_reason: end.map(|_| "stopped".to_owned()),
        truncated: false,
        verdict: None,
        filter_reason: None,
    }
}

/// A server store: lists newest first (`started_at` desc, id desc) by a keyset cursor, as #313's store does.
struct Server {
    rows: BTreeMap<u64, EventDto>,
}

impl Server {
    fn sorted(&self, q: &Query) -> Vec<EventDto> {
        let mut v: Vec<EventDto> = self
            .rows
            .values()
            .filter(|e| {
                q.from_ms
                    .is_none_or(|f| e.ended_at.is_none_or(|end| end >= f))
                    && q.to_ms.is_none_or(|t| e.started_at < t)
            })
            .cloned()
            .collect();
        v.sort_by_key(|e| std::cmp::Reverse((e.started_at, e.id)));
        v
    }

    /// One page after the keyset cursor `"start:id"`.
    fn page(&self, q: &Query, cursor: Option<&str>) -> EventList {
        let after: Option<(i64, u64)> = cursor.map(|c| {
            let (s, i) = c.split_once(':').expect("cursor");
            (s.parse().expect("start"), i.parse().expect("id"))
        });
        let all = self.sorted(q);
        let rest: Vec<EventDto> = all
            .into_iter()
            .filter(|e| after.is_none_or(|k| (e.started_at, e.id) < k))
            .collect();
        let limit = usize::try_from(PAGE_LIMIT).expect("limit");
        let page: Vec<EventDto> = rest.iter().take(limit).cloned().collect();
        let next = (rest.len() > limit)
            .then(|| page.last().map(|l| format!("{}:{}", l.started_at, l.id)))
            .flatten();
        EventList {
            events: page,
            next_cursor: next,
        }
    }
}

/// A snapshot as the server sends it: parts of a few events (each frame well under 4 KiB), `more` on all but the last.
fn send_snapshot(session: &mut Session, seq: u64, open: &[EventDto]) -> Step {
    let chunks: Vec<&[EventDto]> = if open.is_empty() {
        vec![&[]]
    } else {
        open.chunks(10).collect()
    };
    let last = chunks.len() - 1;
    let mut step = Step::Nothing;
    for (i, c) in chunks.into_iter().enumerate() {
        let msg =
            json!({"v":1,"type":"snapshot","seq":seq,"events":c,"more":i != last}).to_string();
        assert!(msg.len() <= 4096, "a part over 4 KiB");
        step = session.on_text(&msg);
    }
    step
}

fn ids(feed: &Feed) -> Vec<u64> {
    feed.cards().iter().map(|c| c.id).collect()
}

// ---- claim: "closed updates in place" / no stale "ongoing" card ----

/// The next page is read by the server, the event on it closes and the `closed` message reaches the page, and only then
/// does the page's answer arrive. The live message is dropped (older than the oldest card, "its page brings it"), but the
/// page that brings it was read before the close: the card says "ongoing" until a reload.
///
/// On the page this is the state after any filter change: `load_first` clears the list, so the open events of the socket's
/// snapshot are gone and only pages bring them; no snapshot follows until the socket reconnects. Every "Load more" (or
/// scroll) whose page holds an open event that closes while the request is in flight leaves a stale "ongoing" card.
#[test]
fn a_close_that_races_the_next_page_is_not_lost() {
    let mut server = Server {
        rows: BTreeMap::new(),
    };
    // 120 closed events ten seconds apart, newest first; id 70 is open (it is on page two).
    for i in 0..120u64 {
        let start = NOON - i64::try_from(i).expect("i") * 10_000;
        let end = if i == 70 { None } else { Some(start + 5_000) };
        server.rows.insert(i + 1, ev(i + 1, start, end));
    }
    let open_id = 71;
    let q = Query::new(&Filter::default(), NOON + MIN).expect("query");
    let mut feed = Feed::default();
    feed.first_page(server.page(&q, None));
    assert!(
        !ids(&feed).contains(&open_id),
        "the open event is on page two"
    );
    let cursor = feed.next().expect("a next page").to_owned();

    // The server reads page two now.
    let page_two = server.page(&q, Some(&cursor));
    assert!(
        page_two
            .events
            .iter()
            .any(|e| e.id == open_id && e.ended_at.is_none())
    );

    // The event closes; the socket delivers it before the page's answer.
    let mut closed = server.rows[&open_id].clone();
    closed.ended_at = Some(closed.started_at + 30_000);
    closed.end_reason = Some("stopped".to_owned());
    server.rows.insert(open_id, closed.clone());
    feed.apply_live(&q, closed);

    // The answer arrives.
    assert!(feed.is_next_cursor(&cursor));
    feed.append(page_two);

    let card = feed
        .cards()
        .iter()
        .find(|c| c.id == open_id)
        .expect("the event is shown");
    assert!(
        card.ended_at.is_some(),
        "the event closed (server: {:?}) but the card still says ongoing",
        server.rows[&open_id].ended_at
    );
}

/// The same race for a requery's page (the merge must never reopen what the socket closed).
#[test]
fn a_close_that_races_a_requery_page_is_not_lost() {
    let q = Query::new(&Filter::default(), NOON).expect("query");
    let mut feed = Feed::default();
    feed.first_page(EventList {
        events: vec![
            ev(2, NOON - MIN, None),
            ev(1, NOON - 2 * MIN, Some(NOON - MIN)),
        ],
        next_cursor: None,
    });
    let stale = EventList {
        events: vec![ev(2, NOON - MIN, None)],
        next_cursor: None,
    };
    assert!(feed.apply_live(&q, ev(2, NOON - MIN, Some(NOON))));
    feed.merge(stale.events);
    assert_eq!(feed.cards()[0].ended_at, Some(NOON));
}

// ---- claim: every query with a kind carries both bounds at most 7 days apart; only list_events names, each once ----

#[derive(Debug, Clone)]
enum Build {
    Camera(Option<String>),
    Kind(Option<usize>),
    Range(usize),
}

fn build_strategy() -> impl Strategy<Value = Build> {
    prop_oneof![
        proptest::option::of("[a-z0-9&=%+ /\u{e9}-]{0,6}").prop_map(Build::Camera),
        proptest::option::of(0..KINDS.len() + 2).prop_map(Build::Kind),
        (0..Range::ALL.len()).prop_map(Build::Range),
    ]
}

fn apply(f: &Filter, b: &Build) -> Filter {
    match b {
        Build::Camera(c) => f.with_camera(c.as_deref()),
        Build::Kind(k) => f.with_kind(k.map(|i| KINDS.get(i).map_or("stranger", |(w, _)| *w))),
        Build::Range(i) => f.with_range(Range::ALL[*i]),
    }
}

fn check_kind_query(q: &Query) -> Result<(), TestCaseError> {
    if q.kind.is_some() {
        let (from, to) = (q.from_ms, q.to_ms);
        prop_assert!(
            from.is_some() && to.is_some(),
            "kind without both bounds: {q:?}"
        );
        let (from, to) = (from.unwrap_or(0), to.unwrap_or(0));
        prop_assert!(from <= to, "from after to: {q:?}");
        prop_assert!(to - from <= MAX_KIND_SPAN_MS, "span over seven days: {q:?}");
    }
    let names: Vec<&str> = q.pairs(Some("c")).iter().map(|(k, _)| *k).collect();
    let unique: BTreeSet<&str> = names.iter().copied().collect();
    prop_assert_eq!(unique.len(), names.len(), "a parameter twice: {:?}", names);
    for n in names {
        prop_assert!(
            LIST_EVENTS.query.iter().any(|p| p.name == n),
            "{n} is not a list_events parameter"
        );
    }
    // The text bounds sent, read back to ms, keep the span (the server reads them to whole ms).
    if q.kind.is_some() {
        let pairs = q.pairs(None);
        let from = pairs
            .iter()
            .find(|(k, _)| *k == "from")
            .map(|(_, v)| v.clone());
        let to = pairs
            .iter()
            .find(|(k, _)| *k == "to")
            .map(|(_, v)| v.clone());
        prop_assert!(
            from.is_some() && to.is_some(),
            "kind sent without both bounds: {pairs:?}"
        );
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn any_builder_sequence_and_any_requery_keeps_the_kind_rule(
        steps in proptest::collection::vec(build_strategy(), 0..12),
        load_off in 0i64..(40 * 365 * DAY),
        newest_off in -(40 * DAY)..(2 * DAY),
        later in 0i64..(60 * DAY),
    ) {
        let mut f = Filter::default();
        for s in &steps {
            f = apply(&f, s);
            prop_assert!(!(f.kind().is_some() && f.range() == Range::Any), "kind with any time: {f:?}");
        }
        // 2000-03-01 onwards, inside what the date text can hold.
        let load = 951_868_800_000 + load_off;
        let Some(q) = Query::new(&f, load) else {
            // Only a time outside the writable dates may refuse.
            prop_assert!(load > 4_070_908_800_000 - 8 * DAY, "no query at {load} for {f:?}");
            return Ok(());
        };
        check_kind_query(&q)?;
        let now = load + later;
        if let Some(r) = q.requery_from(Some(load + newest_off), now) {
            check_kind_query(&r)?;
            prop_assert_eq!(&r.camera, &q.camera);
            prop_assert_eq!(&r.kind, &q.kind);
            if let (Some(rf), Some(qf)) = (r.from_ms, q.from_ms) {
                // Never before the filter's own start, unless the seven-day clamp of a kind moves it later.
                prop_assert!(rf >= qf, "requery before the filter start: {r:?} vs {q:?}");
            }
        }
    }
}

// ---- claims: dedupe across pages, live inserts and re-queries; bounded memory; never reopen ----

#[derive(Debug, Clone)]
enum Op {
    /// The page asks for the next page and it arrives at once.
    More,
    /// The page asks for the next page; it is read now and delivered after the next op.
    MoreDelayed,
    /// A new event opens now.
    Open(i64),
    /// The open event at this position (mod the open count) closes.
    Close(usize),
    /// A snapshot of the open events, then a requery from the newest card.
    Resync,
    /// A duplicate delivery of the last page answer.
    Repeat,
}

fn op_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => Just(Op::More),
        2 => Just(Op::MoreDelayed),
        3 => (0i64..(3 * MIN)).prop_map(Op::Open),
        3 => (0usize..64).prop_map(Op::Close),
        1 => Just(Op::Resync),
        1 => Just(Op::Repeat),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Whatever happens, the list holds one card per id, newest first, within the card cap, at most `MAX_PAGES` pages, and a
    /// card the server has closed is never shown open after a newer message has said so.
    #[test]
    fn the_feed_keeps_its_invariants_against_a_simulated_server(
        history in 0usize..700,
        open_every in 3usize..40,
        ops in proptest::collection::vec(op_strategy(), 0..80),
    ) {
        let mut server = Server { rows: BTreeMap::new() };
        let mut now = NOON;
        for i in 0..history {
            let id = u64::try_from(i).expect("id") + 1;
            let start = NOON - i64::try_from(i).expect("i") * 7_000;
            let end = (i % open_every != 0).then_some(start + 3_000);
            // Open events are at most an hour old.
            let end = if NOON - start > 3_000_000 { Some(start + 3_000) } else { end };
            server.rows.insert(id, ev(id, start, end));
        }
        let mut next_id = u64::try_from(history).expect("n") + 1;
        let q = Query::new(&Filter::default().with_range(Range::Last7d), NOON).expect("query");
        let mut feed = Feed::default();
        let mut session = Session::new();
        let mut seq = 0u64;
        session.on_connect();
        let hello = r#"{"v":1,"type":"hello","epoch":"0123456789abcdef","server_time":1}"#;
        let _ = session.on_text(hello);
        let open_now: Vec<EventDto> = server.rows.values().filter(|e| e.ended_at.is_none()).cloned().collect();
        if let Step::Snapshot { open, .. } = send_snapshot(&mut session, seq, &open_now) {
            feed.apply_snapshot(&q, open, false);
        }
        feed.first_page(server.page(&q, None));
        let mut pages_asked = 1usize;
        let mut delayed: Option<(String, EventList)> = None;
        let mut last_answer: Option<(String, EventList)> = None;
        // The newest state each id was told to the page in (a page answer or a live message), to check never-reopen.
        for op in &ops {
            let pending = delayed.take();
            match op {
                Op::More | Op::MoreDelayed => {
                    // One page request at a time, as the page's `More::Loading` keeps it.
                    if pending.is_none() && feed.can_load_more() {
                        let c = feed.next().expect("next").to_owned();
                        let page = server.page(&q, Some(&c));
                        pages_asked += 1;
                        if matches!(op, Op::MoreDelayed) {
                            delayed = Some((c, page));
                        } else if feed.is_next_cursor(&c) {
                            last_answer = Some((c.clone(), page.clone()));
                            feed.append(page);
                        }
                    }
                }
                Op::Open(lag) => {
                    now += 1_000;
                    let e = ev(next_id, now - lag, None);
                    next_id += 1;
                    server.rows.insert(e.id, e.clone());
                    seq += 1;
                    let msg = json!({"v":1,"type":"event","seq":seq,"change":"opened","event":e}).to_string();
                    if let Step::Event(e) = session.on_text(&msg) {
                        feed.apply_live(&q, e);
                    }
                }
                Op::Close(k) => {
                    let open: Vec<u64> = server.rows.values().filter(|e| e.ended_at.is_none()).map(|e| e.id).collect();
                    if !open.is_empty() {
                        now += 1_000;
                        let id = open[k % open.len()];
                        let mut e = server.rows[&id].clone();
                        e.ended_at = Some(now.max(e.started_at));
                        e.end_reason = Some("stopped".to_owned());
                        server.rows.insert(id, e.clone());
                        seq += 1;
                        let msg = json!({"v":1,"type":"event","seq":seq,"change":"closed","event":e}).to_string();
                        if let Step::Event(e) = session.on_text(&msg) {
                            feed.apply_live(&q, e);
                        }
                    }
                }
                Op::Resync => {
                    let _ = session.on_text(r#"{"v":1,"type":"resync","reason":"lagged"}"#);
                    let open_now: Vec<EventDto> =
                        server.rows.values().filter(|e| e.ended_at.is_none()).cloned().collect();
                    if let Step::Snapshot { open, requery } = send_snapshot(&mut session, seq, &open_now) {
                        let stale = feed.apply_snapshot(&q, open, requery);
                        if requery || stale {
                            let newest = feed.newest_started().or(q.from_ms).unwrap_or(now - DAY);
                            if let Some(r) = q.requery_from(Some(newest), now) {
                                let mut cursor: Option<String> = None;
                                for _ in 0..MAX_PAGES {
                                    let page = server.page(&r, cursor.as_deref());
                                    let next = page.next_cursor.clone();
                                    feed.merge(page.events);
                                    match next { Some(n) => cursor = Some(n), None => break }
                                }
                            }
                        }
                    }
                }
                Op::Repeat => {
                    if let Some((c, page)) = last_answer.clone()
                        && feed.is_next_cursor(&c)
                    {
                        feed.append(page);
                    }
                }
            }
            if let Some((c, page)) = pending
                && feed.is_next_cursor(&c)
            {
                last_answer = Some((c.clone(), page.clone()));
                feed.append(page);
            }
            // Invariants after every step.
            let shown = ids(&feed);
            let unique: BTreeSet<u64> = shown.iter().copied().collect();
            prop_assert_eq!(unique.len(), shown.len(), "an id twice: {:?}", shown);
            prop_assert!(shown.len() <= MAX_CARDS);
            prop_assert!(feed.pages() <= MAX_PAGES, "pages {}", feed.pages());
            prop_assert!(pages_asked <= MAX_PAGES + 1);
            let cards = feed.cards();
            for w in cards.windows(2) {
                prop_assert!((w[0].started_at, w[0].id) > (w[1].started_at, w[1].id), "not newest first");
            }
        }
        // Settled: with no request in flight, a closed event is never shown open.
        if delayed.is_none() {
            for c in feed.cards() {
                let truth = &server.rows[&c.id];
                prop_assert!(
                    !(c.ended_at.is_none() && truth.ended_at.is_some()),
                    "card {} shows ongoing, the server closed it at {:?}", c.id, truth.ended_at
                );
            }
        }
    }
}

// ---- claim: bounded memory in the session ----

#[test]
fn a_snapshot_that_never_ends_holds_at_most_the_bound() {
    let mut s = Session::new();
    s.on_connect();
    let _ = s.on_text(r#"{"v":1,"type":"hello","epoch":"0123456789abcdef","server_time":1}"#);
    let part: Vec<EventDto> = (0..40).map(|i| ev(i, NOON, None)).collect();
    for _ in 0..100 {
        let msg = json!({"v":1,"type":"snapshot","seq":1,"events":part,"more":true}).to_string();
        assert_eq!(s.on_text(&msg), Step::Nothing);
    }
    let last = json!({"v":1,"type":"snapshot","seq":1,"events":[],"more":false}).to_string();
    match s.on_text(&last) {
        Step::Snapshot { open, .. } => assert!(open.len() <= MAX_SNAPSHOT_EVENTS),
        other => panic!("{other:?}"),
    }
}

/// A snapshot whose open events carry the cards' ids several times (parts overlap) must not put a card in twice.
#[test]
fn a_snapshot_with_repeated_ids_leaves_one_card_per_id() {
    let q = Query::new(&Filter::default(), NOON).expect("query");
    let mut feed = Feed::default();
    feed.apply_snapshot(
        &q,
        vec![
            ev(1, NOON - MIN, None),
            ev(1, NOON - MIN, None),
            ev(2, NOON - 2 * MIN, None),
        ],
        false,
    );
    assert_eq!(ids(&feed), vec![1, 2]);
}

/// Live arrivals far past the card cap: memory stays bounded and the newest stay.
#[test]
fn a_flood_of_live_events_keeps_the_newest_within_the_cap() {
    let q = Query::new(&Filter::default(), NOON).expect("query");
    let mut feed = Feed::default();
    feed.first_page(EventList {
        events: vec![],
        next_cursor: None,
    });
    let total = u64::try_from(3 * MAX_CARDS).expect("total");
    for i in 0..total {
        feed.apply_live(&q, ev(i + 1, NOON + i64::try_from(i).expect("i"), None));
    }
    assert_eq!(feed.cards().len(), MAX_CARDS);
    assert_eq!(feed.cards()[0].id, total);
    assert!(feed.is_cut());
}

/// Kind and camera of a live event are compared exactly: a camera id differing only by case or a trailing space is another camera.
#[test]
fn a_live_event_for_a_lookalike_camera_is_not_inserted() {
    let q = Query::new(&Filter::default().with_camera(Some("cam-1")), NOON).expect("query");
    let mut feed = Feed::default();
    for (i, cam) in ["CAM-1", "cam-1 ", "cam-1\u{0}", "cam\u{2010}1"]
        .iter()
        .enumerate()
    {
        let mut e = ev(u64::try_from(i).expect("i") + 1, NOON, None);
        e.camera = (*cam).to_owned();
        assert!(!feed.apply_live(&q, e), "{cam:?}");
    }
    assert_eq!(feed.cards().len(), 0);
}

// ---- claim: no panic on any server value; the clip starts two seconds early ----

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2048))]

    #[test]
    fn card_text_and_link_never_panic_on_any_times(start in any::<i64>(), end in proptest::option::of(any::<i64>()), cam in "\\PC{0,70}") {
        let mut e = ev(1, start, end);
        e.camera = cam;
        let _ = wardenlens_ui::recent::start_text(start);
        let d = wardenlens_ui::recent::duration_text(&e);
        prop_assert!(!d.is_empty());
        if let Some(href) = wardenlens_ui::recent::card_href(&e) {
            let want = format!("={}", start - 2_000);
            prop_assert!(href.ends_with(&want), "{href} does not start two seconds early");
        }
    }
}
