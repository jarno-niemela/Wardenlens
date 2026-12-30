//! Adversary round 4 for #325: the requery base after bed38ac (`apply_snapshot(.., requery)`, `take_requery_base`,
//! `restore_requery_base`, `requery_end`). Public API only; synthetic values; no network, no clock. The page's
//! `run_requery` loop (`recent_page.rs`) is modelled as of bed38ac, including a failing page.
#![cfg(not(target_arch = "wasm32"))]
#![allow(
    clippy::arithmetic_side_effects,
    clippy::panic,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "test code over bounded synthetic values; a failing helper must fail the test loudly"
)]

use std::collections::BTreeMap;

use proptest::prelude::*;
use wardenlens_ui::api::types::{EventDto, EventList};
use wardenlens_ui::recent::{
    Feed, Filter, MAX_PAGES, PAGE_LIMIT, Query, Range, RequeryEnd, requery_end,
};

/// 2026-01-15T12:00:00Z.
const NOON: i64 = 1_768_478_400_000;
const MIN: i64 = 60_000;
const HOUR: i64 = 3_600_000;
const DAY: i64 = 86_400_000;

fn ev(id: u64, cam: &str, kind: &str, start: i64, end: Option<i64>) -> EventDto {
    EventDto {
        id,
        camera: cam.to_owned(),
        kind: kind.to_owned(),
        sources: vec!["onvif".to_owned()],
        started_at: start,
        ended_at: end,
        end_reason: end.map(|_| "stopped".to_owned()),
        truncated: false,
        verdict: None,
        filter_reason: None,
    }
}

/// A keyset-cursor store that honours camera, kind, from and to as #313's route does (`from`: ended at or after, or open;
/// `to`: started before). `fail_at` makes the n-th request (counted from 1) fail.
#[derive(Default)]
struct Server {
    rows: BTreeMap<u64, EventDto>,
    requests: usize,
    fail_at: Option<usize>,
}

impl Server {
    fn page(&mut self, q: &Query, cursor: Option<&str>) -> Result<EventList, ()> {
        self.requests += 1;
        if self.fail_at == Some(self.requests) {
            return Err(());
        }
        let after: Option<(i64, u64)> = cursor.map(|c| {
            let (s, i) = c.split_once(':').expect("cursor");
            (s.parse().expect("start"), i.parse().expect("id"))
        });
        let mut all: Vec<EventDto> = self
            .rows
            .values()
            .filter(|e| matches(q, e))
            .filter(|e| after.is_none_or(|k| (e.started_at, e.id) < k))
            .cloned()
            .collect();
        all.sort_by_key(|e| std::cmp::Reverse((e.started_at, e.id)));
        let limit = usize::try_from(PAGE_LIMIT).expect("limit");
        let page: Vec<EventDto> = all.iter().take(limit).cloned().collect();
        let next = (all.len() > limit)
            .then(|| page.last().map(|l| format!("{}:{}", l.started_at, l.id)))
            .flatten();
        Ok(EventList {
            events: page,
            next_cursor: next,
        })
    }

    fn open(&self) -> Vec<EventDto> {
        self.rows
            .values()
            .filter(|e| e.ended_at.is_none())
            .cloned()
            .collect()
    }
}

fn matches(q: &Query, e: &EventDto) -> bool {
    q.camera.as_ref().is_none_or(|c| *c == e.camera)
        && q.kind.as_ref().is_none_or(|k| *k == e.kind)
        && q.from_ms
            .is_none_or(|f| e.ended_at.is_none_or(|end| end >= f))
        && q.to_ms.is_none_or(|t| e.started_at < t)
}

/// `recent_page::run_requery` as of bed38ac: base from `take_requery_base`, else the filter's start, else a day back; at
/// most `MAX_PAGES` pages, cursor taken per page; the end decided by `requery_end`, a failure restoring the base.
/// NOTE: models the pre-#603 page (always the hour lookback via `requery_from(Some(..))`, the older cut/failure order); `adv_603_r1` and `adv_325_r5` model the current one.
fn requery(feed: &mut Feed, server: &mut Server, q: &Query, now: i64) {
    let saved_base = feed.take_requery_base();
    let newest = saved_base.or(q.from_ms).unwrap_or(now - DAY);
    let Some(r) = q.requery_from(Some(newest), now) else {
        return;
    };
    let mut cursor: Option<String> = None;
    let mut errored = false;
    for _ in 0..MAX_PAGES {
        if let Ok(page) = server.page(&r, cursor.take().as_deref()) {
            let next = page.next_cursor.clone();
            feed.merge(page.events);
            match next {
                Some(n) => cursor = Some(n),
                None => break,
            }
        } else {
            errored = true;
            break;
        }
    }
    match requery_end(cursor.is_some(), errored, true) {
        RequeryEnd::Nothing => {}
        RequeryEnd::MarkCut => feed.mark_cut(),
        RequeryEnd::MarkCutAndRestoreBase => {
            feed.mark_cut();
            feed.mark_requery_failed(saved_base);
        }
    }
}

/// A feed that has applied a snapshot already (#603): the FIRST snapshot after a load's first page now asks for a requery
/// (the late first snapshot), so the tests below, about a LATER snapshot, start from a synced feed.
fn synced_feed(q: &Query) -> Feed {
    let mut feed = Feed::default();
    let _ = feed.apply_snapshot(q, vec![], false);
    feed.clear();
    feed
}

/// The scenario every empty-list test shares: the page loads at NOON with a filter that matches nothing yet, the socket
/// syncs, then drops for three hours. In the gap one matching event opens and closes (A) and another opens and is still
/// open at the reconnect (Y). The reconnect's snapshot carries Y and asks for a requery.
fn empty_list_gap(filter: &Filter) -> (Feed, Server, Query, i64) {
    let q = Query::new(filter, NOON).expect("query");
    let mut server = Server::default();
    // Other cameras' history: present, never matching.
    for i in 0..30u64 {
        let s = NOON - 2 * HOUR + i64::try_from(i).expect("i") * MIN;
        server
            .rows
            .insert(i + 1, ev(i + 1, "cam-9", "motion", s, Some(s + 1_000)));
    }
    let mut feed = synced_feed(&q);
    feed.first_page(server.page(&q, None).expect("first page"));
    assert!(feed.cards().is_empty(), "nothing matches at load");
    // The first connection: nothing open, no requery.
    assert!(!feed.apply_snapshot(&q, vec![], false));
    // The socket drops. A opens and closes ten minutes into the gap; Y opens a minute before the reconnect.
    let a = ev(
        100,
        "cam-1",
        "person",
        NOON + 10 * MIN,
        Some(NOON + 11 * MIN),
    );
    let reconnect = NOON + 3 * HOUR;
    let y = ev(101, "cam-1", "person", reconnect - MIN, None);
    server.rows.insert(a.id, a);
    server.rows.insert(y.id, y);
    let open = server.open();
    let _ = feed.apply_snapshot(&q, open, true);
    (feed, server, q, reconnect)
}

fn listed(feed: &Feed, id: u64) -> bool {
    feed.cards().iter().any(|c| c.id == id)
}

/// bed38ac changed the base of a requery over a list that was empty before the snapshot: it used to be the filter's start
/// (or a day back), it is now the newest card AFTER the merge, i.e. the snapshot's own open event. After a long gap that
/// requery counts from an hour before the reconnect, so an event that opened and closed early in the gap is never listed,
/// and nothing says the list is incomplete.
#[test]
fn a_reconnect_over_an_empty_list_lists_the_event_that_closed_early_in_the_gap() {
    let filter = Filter::default()
        .with_range(Range::Last24h)
        .with_camera(Some("cam-1"));
    let (mut feed, mut server, q, now) = empty_list_gap(&filter);
    requery(&mut feed, &mut server, &q, now);
    assert!(listed(&feed, 101), "Y (open at the snapshot) is listed");
    assert!(
        listed(&feed, 100) || feed.is_cut(),
        "A (opened and closed in the gap, matches the filter) is missing and the list is not cut: {:?}",
        feed.cards().iter().map(|c| c.id).collect::<Vec<_>>()
    );
}

/// The same with "any time" (no filter start: the old fallback was a day back).
#[test]
fn a_reconnect_over_an_empty_any_time_list_lists_the_event_that_closed_early_in_the_gap() {
    let filter = Filter::default()
        .with_range(Range::Any)
        .with_camera(Some("cam-1"));
    let (mut feed, mut server, q, now) = empty_list_gap(&filter);
    requery(&mut feed, &mut server, &q, now);
    assert!(
        listed(&feed, 100) || feed.is_cut(),
        "A is missing and the list is not cut: {:?}",
        feed.cards().iter().map(|c| c.id).collect::<Vec<_>>()
    );
}

/// The same under a kind filter (the requery carries both bounds).
#[test]
fn a_reconnect_over_an_empty_kind_list_lists_the_event_that_closed_early_in_the_gap() {
    let filter = Filter::default()
        .with_kind(Some("person"))
        .with_range(Range::Last24h);
    let (mut feed, mut server, q, now) = empty_list_gap(&filter);
    requery(&mut feed, &mut server, &q, now);
    assert!(
        listed(&feed, 100) || feed.is_cut(),
        "A is missing and the list is not cut: {:?}",
        feed.cards().iter().map(|c| c.id).collect::<Vec<_>>()
    );
}

/// The base itself: a snapshot that asks for a requery over an empty list must not hand the requery a base newer than
/// the gap (the snapshot's own open event). Before bed38ac it was `None` (the filter's start).
#[test]
fn the_base_of_a_reconnect_over_an_empty_list_is_not_the_snapshot_s_own_event() {
    let q = Query::new(&Filter::default().with_range(Range::Last24h), NOON).expect("query");
    let mut feed = synced_feed(&q);
    feed.first_page(EventList {
        events: vec![],
        next_cursor: None,
    });
    let _ = feed.apply_snapshot(&q, vec![], false);
    let y = NOON + 3 * HOUR;
    let _ = feed.apply_snapshot(&q, vec![ev(7, "cam-1", "motion", y, None)], true);
    let base = feed.take_requery_base();
    assert!(
        base.is_none_or(|b| b < NOON),
        "base {base:?} is the snapshot's own event, 3 h after the list was last known complete"
    );
}

// ---- failure, restore, and orders (these pass; they pin the round-3 fixes) ----

/// A requery whose second page fails marks the list cut and keeps the base; the next reconnect's requery, which succeeds,
/// counts from that base and lists the close the failed one missed.
#[test]
fn a_failed_requery_page_keeps_the_base_for_the_next_reconnect() {
    let q = Query::new(&Filter::default().with_range(Range::Last24h), NOON).expect("query");
    let mut server = Server::default();
    // X open at load; 120 events after it, in the gap; X closes early in the gap.
    let x = ev(1, "cam-1", "motion", NOON - 5 * MIN, None);
    server.rows.insert(1, x.clone());
    let mut feed = synced_feed(&q);
    feed.first_page(server.page(&q, None).expect("first"));
    assert!(!feed.apply_snapshot(&q, vec![x.clone()], false));
    let mut closed_x = x;
    closed_x.ended_at = Some(NOON + MIN);
    server.rows.insert(1, closed_x);
    for i in 0..120u64 {
        let s = NOON + 2 * MIN + i64::try_from(i).expect("i") * 30_000;
        server
            .rows
            .insert(10 + i, ev(10 + i, "cam-1", "motion", s, Some(s + 1_000)));
    }
    let now = NOON + 2 * HOUR;
    assert!(feed.apply_snapshot(&q, vec![], true), "X omitted");
    server.requests = 0;
    server.fail_at = Some(2);
    requery(&mut feed, &mut server, &q, now);
    assert!(feed.is_cut(), "a failed requery says the list is cut");
    assert_eq!(
        feed.cards().iter().find(|c| c.id == 1).expect("X").ended_at,
        None,
        "X's close is on the page that failed"
    );
    // The next reconnect: nothing new; the requery must still reach X.
    server.fail_at = None;
    let _ = feed.apply_snapshot(&q, vec![], true);
    requery(&mut feed, &mut server, &q, now + MIN);
    assert_eq!(
        feed.cards().iter().find(|c| c.id == 1).expect("X").ended_at,
        Some(NOON + MIN)
    );
}

/// Two reconnect snapshots before the requery of the first one runs (it was busy): the older base wins, and a live arrival
/// between them does not move it forward.
#[test]
fn two_reconnects_before_one_requery_keep_the_oldest_base() {
    let q = Query::new(&Filter::default().with_range(Range::Last24h), NOON).expect("query");
    let mut feed = Feed::default();
    feed.first_page(EventList {
        events: vec![ev(1, "cam-1", "motion", NOON, Some(NOON + 1))],
        next_cursor: None,
    });
    let _ = feed.apply_snapshot(&q, vec![], false);
    let _ = feed.apply_snapshot(
        &q,
        vec![ev(2, "cam-1", "motion", NOON + 2 * HOUR, None)],
        true,
    );
    feed.apply_live(
        &q,
        ev(
            3,
            "cam-1",
            "motion",
            NOON + 3 * HOUR,
            Some(NOON + 3 * HOUR + 1),
        ),
    );
    let _ = feed.apply_snapshot(&q, vec![], true);
    assert_eq!(feed.take_requery_base(), Some(NOON));
    // Used once; then the oldest unconfirmed open card (2 is open and not in the last snapshot).
    assert_eq!(feed.take_requery_base(), Some(NOON + 2 * HOUR));
}

/// A first snapshot (no requery) after a restored base does not drop the restored base.
#[test]
fn a_snapshot_without_a_requery_keeps_a_restored_base() {
    let q = Query::new(&Filter::default().with_range(Range::Last24h), NOON).expect("query");
    let mut feed = Feed::default();
    feed.first_page(EventList {
        events: vec![ev(1, "cam-1", "motion", NOON, Some(NOON + 1))],
        next_cursor: None,
    });
    feed.mark_requery_failed(Some(NOON - HOUR));
    let _ = feed.apply_snapshot(&q, vec![], false);
    assert_eq!(feed.take_requery_base(), Some(NOON - HOUR));
}

// ---- multi-tick: long gaps, failing requery pages; oracle: complete or cut ----

#[derive(Debug, Clone)]
enum Op {
    /// An event opens now on camera 0 or 1.
    Open(u8),
    /// The open event at this position closes now.
    Close(usize),
    /// Time passes (up to five hours).
    Wait(i64),
    /// The socket drops.
    Drop,
    /// The socket reconnects; `fail` makes that requery's page n fail.
    Reconnect(Option<usize>),
}

fn op_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => (0u8..2).prop_map(Op::Open),
        4 => (0usize..16).prop_map(Op::Close),
        2 => (1i64..(5 * HOUR)).prop_map(Op::Wait),
        1 => Just(Op::Drop),
        2 => proptest::option::weighted(0.3, 1usize..3).prop_map(Op::Reconnect),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Whatever the gaps and failures, once the socket is back and a requery succeeded, the list holds every matching
    /// server event that ended in the last hour before the page's last full view, or says it is cut. Few events: every
    /// list fits one page, so "cut" only comes from a failure.
    #[test]
    fn after_a_successful_reconnect_nothing_in_the_gap_is_silently_missing(
        cam in 0u8..2,
        ops in proptest::collection::vec(op_strategy(), 0..40),
    ) {
        let camera = if cam == 0 { "cam-1" } else { "cam-2" };
        let filter = Filter::default().with_range(Range::Last7d).with_camera(Some(camera));
        let mut now = NOON;
        let q = Query::new(&filter, now).expect("query");
        let mut server = Server::default();
        let mut feed = Feed::default();
        feed.first_page(server.page(&q, None).expect("first"));
        let _ = feed.apply_snapshot(&q, vec![], false);
        let mut connected = true;
        let mut next_id = 1u64;
        for op in &ops {
            match op {
                Op::Open(c) => {
                    now += 1_000;
                    let cam = if *c == 0 { "cam-1" } else { "cam-2" };
                    let e = ev(next_id, cam, "motion", now, None);
                    next_id += 1;
                    server.rows.insert(e.id, e.clone());
                    if connected { feed.apply_live(&q, e); }
                }
                Op::Close(k) => {
                    let open: Vec<u64> = server.open().iter().map(|e| e.id).collect();
                    if !open.is_empty() {
                        now += 1_000;
                        let id = open[k % open.len()];
                        let mut e = server.rows[&id].clone();
                        // Events last at most an hour.
                        e.ended_at = Some(now.min(e.started_at + HOUR));
                        e.end_reason = Some("stopped".to_owned());
                        server.rows.insert(id, e.clone());
                        if connected { feed.apply_live(&q, e); }
                    }
                }
                Op::Wait(d) => {
                    // An event open longer than an hour is closed at its hour (the engine's cap) while time passes.
                    now += d;
                    let open: Vec<u64> = server.open().iter().map(|e| e.id).collect();
                    for id in open {
                        let mut e = server.rows[&id].clone();
                        if now - e.started_at >= HOUR {
                            e.ended_at = Some(e.started_at + HOUR);
                            e.end_reason = Some("max_duration".to_owned());
                            server.rows.insert(id, e.clone());
                            if connected { feed.apply_live(&q, e); }
                        }
                    }
                }
                Op::Drop => connected = false,
                Op::Reconnect(fail) => {
                    if !connected {
                        connected = true;
                        server.requests = 0;
                        server.fail_at = *fail;
                        let stale = feed.apply_snapshot(&q, server.open(), true);
                        let _ = stale;
                        requery(&mut feed, &mut server, &q, now);
                        server.fail_at = None;
                    }
                }
            }
        }
        if !connected {
            server.requests = 0;
            let _ = feed.apply_snapshot(&q, server.open(), true);
            requery(&mut feed, &mut server, &q, now);
        }
        if !feed.is_cut() {
            for e in server.rows.values().filter(|e| matches(&q, e)) {
                let card = feed.cards().iter().find(|c| c.id == e.id);
                prop_assert!(
                    card.is_some(),
                    "event {} ({:?}..{:?}) missing; cards {:?}",
                    e.id, e.started_at - NOON, e.ended_at.map(|x| x - NOON),
                    feed.cards().iter().map(|c| c.id).collect::<Vec<_>>()
                );
                prop_assert_eq!(card.expect("card").ended_at, e.ended_at, "event {} end", e.id);
            }
        }
    }
}
