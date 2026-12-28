//! Tests of the ports through in-memory fakes (ARCH-3): the documented list order (newest first,
//! ties by id, stable cursor), the store's monotonic upsert, the feed and the error messages.

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use super::*;
use crate::camera::CameraId;
use crate::time::UnixMs;

fn block_on<F: Future>(f: F) -> F::Output {
    let mut f = pin!(f);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

fn is_send<T: Send>(t: T) -> T {
    t
}

fn t(ms: i64) -> UnixMs {
    UnixMs::new(946_684_800_000 + ms).unwrap()
}

fn cam(s: &str) -> CameraId {
    CameraId::new(s).unwrap()
}

fn id(n: u64) -> EventId {
    EventId::new(n).unwrap()
}

fn open_event(n: u64, camera: &str, kind: EventKind, start: i64) -> Event {
    Event::new(EventParts {
        id: id(n),
        camera: cam(camera),
        kind,
        sources: EventSources::of(EventSource::Onvif),
        started_at: t(start),
        end: EventEnd::Open,
        updated_at: t(start),
        verdict: crate::events::Verdict::None,
    })
    .unwrap()
}

fn closed_event(n: u64, camera: &str, start: i64, end: i64) -> Event {
    let mut p = open_event(n, camera, EventKind::Motion, start).into_parts();
    p.end = EventEnd::Closed {
        at: t(end),
        reason: EndReason::Stopped,
    };
    p.updated_at = t(end);
    Event::new(p).unwrap()
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("fake store refused the write")]
struct FakeError;

#[derive(Default)]
struct Inner {
    rows: BTreeMap<EventId, Event>,
    last_id: u64,
}

/// An in-memory store and lister. Never holds its lock across an await (there is none).
#[derive(Default)]
struct Fake(Mutex<Inner>);

impl Fake {
    fn rows(&self) -> BTreeMap<EventId, Event> {
        self.0.lock().unwrap().rows.clone()
    }

    fn put(&self, e: Event) {
        let mut g = self.0.lock().unwrap();
        g.last_id = g.last_id.max(e.id().get());
        g.rows.insert(e.id(), e);
    }

    fn close_all_open(&self, keep: &[EventId], now: UnixMs, reason: EndReason) -> u64 {
        let mut g = self.0.lock().unwrap();
        let mut n = 0;
        for e in g.rows.values_mut() {
            if e.is_open() && !keep.contains(&e.id()) {
                let mut p = e.clone().into_parts();
                let end = now
                    .as_i64()
                    .max(p.started_at.as_i64())
                    .min(p.started_at.as_i64() + MAX_EVENT_DURATION_MS);
                p.end = EventEnd::Closed {
                    at: UnixMs::new(end).unwrap(),
                    reason,
                };
                p.updated_at = p.updated_at.max(UnixMs::new(end).unwrap());
                *e = Event::new(p).unwrap();
                n += 1;
            }
        }
        n
    }
}

impl EventStore for Fake {
    type Error = FakeError;

    fn apply(&self, tr: &Transition) -> impl Future<Output = Result<(), FakeError>> + Send {
        let mut g = self.0.lock().unwrap();
        let incoming = tr.event.clone();
        let merged = match g.rows.get(&incoming.id()) {
            None => incoming,
            Some(old) if !old.is_open() => old.clone(),
            Some(old) => {
                let mut p = old.clone().into_parts();
                p.sources = p.sources.union(incoming.sources());
                p.end = incoming.end();
                p.updated_at = p.updated_at.max(incoming.updated_at());
                Event::new(p).unwrap()
            }
        };
        g.last_id = g.last_id.max(merged.id().get());
        g.rows.insert(merged.id(), merged);
        async { Ok(()) }
    }

    fn touch(
        &self,
        ids: &[EventId],
        at: UnixMs,
    ) -> impl Future<Output = Result<(), FakeError>> + Send {
        let mut g = self.0.lock().unwrap();
        for i in ids {
            if let Some(e) = g.rows.get_mut(i)
                && e.is_open()
            {
                let mut p = e.clone().into_parts();
                p.updated_at = p.updated_at.max(at);
                *e = Event::new(p).unwrap();
            }
        }
        async { Ok(()) }
    }

    fn recover_open(&self, now: UnixMs) -> impl Future<Output = Result<u64, FakeError>> + Send {
        let n = self.close_all_open(&[], now, EndReason::Restart);
        async move { Ok(n) }
    }

    fn sweep_orphans(
        &self,
        keep: &[EventId],
        now: UnixMs,
    ) -> impl Future<Output = Result<u64, FakeError>> + Send {
        let n = self.close_all_open(keep, now, EndReason::Abandoned);
        async move { Ok(n) }
    }

    fn next_id(&self) -> impl Future<Output = Result<EventId, FakeError>> + Send {
        let mut g = self.0.lock().unwrap();
        g.last_id += 1;
        let n = EventId::new(g.last_id).map_err(|_| FakeError);
        async move { n }
    }

    fn prune(
        &self,
        policy: &PrunePolicy,
        _now: UnixMs,
    ) -> impl Future<Output = Result<PruneReport, FakeError>> + Send {
        // Rule 2 only: the oldest closed rows of each camera down to the cap; open rows stay.
        let mut g = self.0.lock().unwrap();
        let cap = usize::try_from(policy.max_rows_per_camera()).unwrap_or(usize::MAX);
        let mut report = PruneReport::default();
        let cameras: Vec<CameraId> = g.rows.values().map(|e| e.camera().clone()).collect();
        for c in cameras {
            let mut mine: Vec<(UnixMs, EventId, bool)> = g
                .rows
                .values()
                .filter(|e| *e.camera() == c)
                .map(|e| (e.started_at(), e.id(), e.is_open()))
                .collect();
            mine.sort();
            let mut over = mine.len().saturating_sub(cap);
            for (_, i, open) in mine {
                if over == 0 {
                    break;
                }
                if !open && g.rows.remove(&i).is_some() {
                    report.camera_cap += 1;
                    over -= 1;
                }
            }
        }
        async move { Ok(report) }
    }
}

fn filter_key(f: &EventFilter) -> u64 {
    let mut h = DefaultHasher::new();
    f.hash(&mut h);
    h.finish()
}

fn make_cursor(f: &EventFilter, e: &Event) -> EventCursor {
    EventCursor::from_token(format!(
        "{}.{}.{:x}",
        e.started_at().as_i64(),
        e.id().get(),
        filter_key(f)
    ))
    .unwrap()
}

fn parse_cursor(filter: &EventFilter, cursor: &EventCursor) -> Result<(i64, u64), EventListError> {
    let mut parts = cursor.as_token().split('.');
    let (Some(start), Some(number), Some(key), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(EventListError::InvalidCursor);
    };
    let start: i64 = start.parse().map_err(|_| EventListError::InvalidCursor)?;
    let number: u64 = number.parse().map_err(|_| EventListError::InvalidCursor)?;
    if u64::from_str_radix(key, 16) != Ok(filter_key(filter)) {
        return Err(EventListError::InvalidCursor);
    }
    Ok((start, number))
}

impl EventLister for Fake {
    fn list(
        &self,
        filter: &EventFilter,
        limit: EventLimit,
        cursor: Option<&EventCursor>,
    ) -> impl Future<Output = Result<EventPage, EventListError>> + Send {
        let result = (|| {
            let after = cursor.map(|c| parse_cursor(filter, c)).transpose()?;
            let mut hits: Vec<Event> = self
                .rows()
                .into_values()
                .filter(|e| filter.matches(e))
                .filter(|e| {
                    after.is_none_or(|(s, i)| (e.started_at().as_i64(), e.id().get()) < (s, i))
                })
                .collect();
            hits.sort_by_key(|e| std::cmp::Reverse((e.started_at(), e.id())));
            let more = hits.len() > limit.get();
            hits.truncate(limit.get());
            let next = if more {
                hits.last().map(|e| make_cursor(filter, e))
            } else {
                None
            };
            Ok(EventPage::new(hits, next))
        })();
        async move { result }
    }

    fn get(
        &self,
        i: EventId,
    ) -> impl Future<Output = Result<Option<Event>, EventListError>> + Send {
        let found = self.rows().get(&i).cloned();
        async move { Ok(found) }
    }
}

fn any() -> EventFilter {
    EventFilter::new(None, &[], None, None).unwrap()
}

fn ids(p: &EventPage) -> Vec<u64> {
    p.items.iter().map(|e| e.id().get()).collect()
}

fn lim(n: usize) -> EventLimit {
    EventLimit::new(n).unwrap()
}

#[test]
fn list_is_newest_first_with_ties_broken_by_id_descending() {
    let fake = Fake::default();
    // Inserted in scrambled order; 3, 5 and 2 tie on the same start time.
    for (n, start) in [(1, 10), (3, 50), (5, 50), (2, 50), (4, 70), (6, 5)] {
        fake.put(open_event(n, "cam-a", EventKind::Motion, start));
    }
    let page = block_on(is_send(fake.list(&any(), lim(100), None))).unwrap();
    assert_eq!(ids(&page), vec![4, 5, 3, 2, 1, 6]);
    assert!(page.next.is_none());
}

#[test]
fn cursor_walk_visits_every_event_once_including_ties_at_the_page_edge() {
    let fake = Fake::default();
    for n in 1..=7u64 {
        // Every event starts at the same instant: the whole order is the id tie-break.
        fake.put(open_event(n, "cam-a", EventKind::Motion, 100));
    }
    for page_size in 1..=8usize {
        let mut seen = Vec::new();
        let mut cursor: Option<EventCursor> = None;
        let mut pages = 0;
        loop {
            let p = block_on(fake.list(&any(), lim(page_size), cursor.as_ref())).unwrap();
            assert!(p.items.len() <= page_size);
            seen.extend(ids(&p));
            pages += 1;
            assert!(pages <= 8, "walk must terminate");
            match p.next {
                Some(c) => {
                    assert!(c.as_token().len() <= MAX_CURSOR_BYTES);
                    cursor = Some(c);
                }
                None => break,
            }
        }
        assert_eq!(seen, vec![7, 6, 5, 4, 3, 2, 1], "page size {page_size}");
    }
}

#[test]
fn next_is_none_when_exactly_a_full_page_remains() {
    let fake = Fake::default();
    for n in 1..=4u64 {
        fake.put(open_event(
            n,
            "cam-a",
            EventKind::Motion,
            i64::try_from(n).unwrap(),
        ));
    }
    let p = block_on(fake.list(&any(), lim(4), None)).unwrap();
    assert_eq!(p.items.len(), 4);
    assert!(p.next.is_none(), "no event beyond the page: no cursor");
    let p = block_on(fake.list(&any(), lim(3), None)).unwrap();
    assert!(p.next.is_some());
    let p2 = block_on(fake.list(&any(), lim(3), p.next.as_ref())).unwrap();
    assert_eq!(ids(&p2), vec![1]);
    assert!(p2.next.is_none());
}

#[test]
fn cursor_is_stable_under_inserts_between_pages() {
    let fake = Fake::default();
    for (n, start) in [(1, 10), (2, 20), (3, 30), (4, 40)] {
        fake.put(open_event(n, "cam-a", EventKind::Motion, start));
    }
    let first = block_on(fake.list(&any(), lim(2), None)).unwrap();
    assert_eq!(ids(&first), vec![4, 3]);
    // A newer event, a tie with the cursor's position that sorts before it (higher id), and an
    // older one arrive between the pages.
    fake.put(open_event(9, "cam-a", EventKind::Motion, 99));
    fake.put(open_event(8, "cam-a", EventKind::Motion, 30));
    fake.put(open_event(7, "cam-a", EventKind::Motion, 15));
    let second = block_on(fake.list(&any(), lim(10), first.next.as_ref())).unwrap();
    assert_eq!(
        ids(&second),
        vec![2, 7, 1],
        "the newer rows and the tie above the cursor are not shown; the older row is, in order"
    );
}

#[test]
fn cursor_bound_to_its_filter_and_garbage_are_invalid() {
    let fake = Fake::default();
    for n in 1..=3u64 {
        fake.put(open_event(
            n,
            "cam-a",
            EventKind::Motion,
            i64::try_from(n).unwrap(),
        ));
    }
    let page = block_on(fake.list(&any(), lim(1), None)).unwrap();
    let c = page.next.unwrap();
    let other = EventFilter::new(Some(cam("cam-a")), &[], None, None).unwrap();
    assert_eq!(
        block_on(fake.list(&other, lim(1), Some(&c))),
        Err(EventListError::InvalidCursor),
        "foreign cursor"
    );
    for junk in ["", "x", "1.2", "1.2.3.4", "a.b.c", "-1.-1.0", "1.2.zz"] {
        let c = EventCursor::from_token(junk.to_owned()).unwrap();
        assert_eq!(
            block_on(fake.list(&any(), lim(1), Some(&c))),
            Err(EventListError::InvalidCursor),
            "{junk:?}"
        );
    }
}

#[test]
fn list_applies_the_filter() {
    let fake = Fake::default();
    fake.put(open_event(1, "cam-a", EventKind::Motion, 10));
    fake.put(open_event(2, "cam-b", EventKind::Person, 20));
    fake.put(closed_event(3, "cam-a", 30, 40));
    let f = EventFilter::new(Some(cam("cam-a")), &[], None, None).unwrap();
    assert_eq!(
        ids(&block_on(fake.list(&f, lim(10), None)).unwrap()),
        vec![3, 1]
    );
    let f = EventFilter::new(None, &[EventKind::Person], None, None).unwrap();
    assert_eq!(
        ids(&block_on(fake.list(&f, lim(10), None)).unwrap()),
        vec![2]
    );
    let f = EventFilter::new(None, &[], Some(t(35)), Some(t(1000))).unwrap();
    assert_eq!(
        ids(&block_on(fake.list(&f, lim(10), None)).unwrap()),
        vec![3, 2, 1]
    );
    assert_eq!(block_on(fake.get(id(2))).unwrap().unwrap().id(), id(2));
    assert_eq!(block_on(is_send(fake.get(id(99)))).unwrap(), None);
}

#[test]
fn apply_is_a_monotonic_upsert() {
    let fake = Fake::default();
    let tr = |change, event: Event| Transition {
        seq: 1,
        change,
        event,
    };
    let opened = open_event(1, "cam-a", EventKind::Motion, 100);
    block_on(is_send(fake.apply(&tr(Change::Opened, opened.clone())))).unwrap();
    // The second source joins; sources only grow.
    let mut p = opened.clone().into_parts();
    p.sources = EventSources::of(EventSource::Cgi);
    p.updated_at = t(150);
    block_on(fake.apply(&tr(Change::Updated, Event::new(p).unwrap()))).unwrap();
    let row = fake.rows()[&id(1)].clone();
    assert_eq!(row.sources().bits(), 5, "onvif 1 | cgi 4");
    assert_eq!(row.updated_at(), t(150));
    // Close it.
    let mut p = row.clone().into_parts();
    p.end = EventEnd::Closed {
        at: t(200),
        reason: EndReason::Stopped,
    };
    p.updated_at = t(200);
    block_on(fake.apply(&tr(Change::Closed, Event::new(p).unwrap()))).unwrap();
    // A later, stale write of the open event, and a second close, never reopen or move a closed row.
    block_on(fake.apply(&tr(Change::Updated, opened))).unwrap();
    let mut p = row.into_parts();
    p.end = EventEnd::Closed {
        at: t(900),
        reason: EndReason::Restart,
    };
    block_on(fake.apply(&tr(Change::Closed, Event::new(p).unwrap()))).unwrap();
    let row = fake.rows()[&id(1)].clone();
    assert_eq!(row.ended_at(), Some(t(200)));
    assert_eq!(row.end_reason(), Some(EndReason::Stopped));
}

#[test]
fn the_default_apply_batch_applies_every_transition() {
    let fake = Fake::default();
    let tr = |change, event: Event| Transition {
        seq: 1,
        change,
        event,
    };
    let a = open_event(1, "cam-a", EventKind::Motion, 100);
    let b = open_event(2, "cam-a", EventKind::Person, 110);
    let batch = [tr(Change::Opened, a), tr(Change::Opened, b)];
    block_on(is_send(fake.apply_batch(&batch))).unwrap();
    assert_eq!(fake.rows().len(), 2);
    // The default of an empty batch is a no-op.
    block_on(fake.apply_batch(&[])).unwrap();
    assert_eq!(fake.rows().len(), 2);
}

#[test]
fn touch_recover_sweep_and_next_id() {
    let fake = Fake::default();
    fake.put(open_event(1, "cam-a", EventKind::Motion, 100));
    fake.put(open_event(2, "cam-a", EventKind::Person, 100));
    fake.put(closed_event(3, "cam-a", 100, 150));
    block_on(is_send(fake.touch(&[id(1), id(3), id(77)], t(500)))).unwrap();
    assert_eq!(fake.rows()[&id(1)].updated_at(), t(500));
    assert_eq!(
        fake.rows()[&id(3)].updated_at(),
        t(150),
        "closed rows are not touched"
    );
    block_on(fake.touch(&[id(1)], t(10))).unwrap();
    assert_eq!(
        fake.rows()[&id(1)].updated_at(),
        t(500),
        "touch never lowers"
    );

    assert_eq!(
        block_on(is_send(fake.sweep_orphans(&[id(1)], t(600)))).unwrap(),
        1
    );
    assert_eq!(fake.rows()[&id(2)].end_reason(), Some(EndReason::Abandoned));
    assert!(fake.rows()[&id(1)].is_open());
    assert_eq!(block_on(is_send(fake.recover_open(t(700)))).unwrap(), 1);
    assert_eq!(fake.rows()[&id(1)].end_reason(), Some(EndReason::Restart));
    assert_eq!(block_on(fake.recover_open(t(800))).unwrap(), 0);

    let a = block_on(is_send(fake.next_id())).unwrap();
    let b = block_on(fake.next_id()).unwrap();
    assert!(a > id(3) && b > a, "ids are fresh and increasing");
}

#[test]
fn prune_never_removes_an_open_event() {
    let fake = Fake::default();
    // 150 closed events plus one open, the oldest of all.
    fake.put(open_event(1000, "cam-a", EventKind::Motion, 1));
    for n in 1..=150u64 {
        let s = i64::try_from(n).unwrap() * 10;
        fake.put(closed_event(n, "cam-a", s, s + 1));
    }
    let policy = PrunePolicy::new(100).unwrap();
    let r = block_on(is_send(fake.prune(&policy, t(0)))).unwrap();
    assert_eq!(r.camera_cap, 51, "151 rows down to 100");
    assert_eq!(fake.rows().len(), 100);
    assert!(
        fake.rows().contains_key(&id(1000)),
        "the open event survived"
    );
}

#[test]
fn prune_policy_bounds() {
    assert_eq!(
        PrunePolicy::new(99),
        Err(PrunePolicyError::RowCapOutOfRange)
    );
    assert_eq!(PrunePolicy::new(100).unwrap().max_rows_per_camera(), 100);
    assert_eq!(
        PrunePolicy::new(200_000).unwrap().max_rows_per_camera(),
        200_000
    );
    assert_eq!(
        PrunePolicy::new(200_001),
        Err(PrunePolicyError::RowCapOutOfRange)
    );
    assert_eq!(PrunePolicy::new(0), Err(PrunePolicyError::RowCapOutOfRange));
    assert_eq!(
        PrunePolicy::new(u32::MAX),
        Err(PrunePolicyError::RowCapOutOfRange)
    );
    assert_eq!(PrunePolicy::default().max_rows_per_camera(), 20_000);
    assert_eq!(BACKSTOP_ROWS, 1_000_000);
    assert_eq!(
        PrunePolicyError::RowCapOutOfRange.to_string(),
        "per-camera row cap is outside 100 to 200000"
    );
}

#[test]
fn list_and_feed_error_messages() {
    assert_eq!(EventListError::InvalidCursor.to_string(), "invalid cursor");
    assert_eq!(EventListError::Failed.to_string(), "event listing failed");
    assert_eq!(
        FeedError::Lagged(7).to_string(),
        "feed lagged and missed 7 transitions"
    );
    assert_eq!(FeedError::Closed.to_string(), "feed closed");
}

struct FakeFeed(VecDeque<Result<Transition, FeedError>>);

impl EventFeed for FakeFeed {
    fn recv(&mut self) -> impl Future<Output = Result<Transition, FeedError>> + Send {
        let item = self.0.pop_front().unwrap_or(Err(FeedError::Closed));
        async move { item }
    }
}

struct FakeService {
    open: Arc<[Arc<Event>]>,
}

impl EventSubscribe for FakeService {
    type Feed = FakeFeed;

    fn subscribe(&self) -> Subscription<FakeFeed> {
        let next = Transition {
            seq: 5,
            change: Change::Closed,
            event: closed_event(1, "cam-a", 1, 2),
        };
        Subscription {
            feed: FakeFeed(VecDeque::from([Err(FeedError::Lagged(3)), Ok(next)])),
            seq: 4,
            open: Arc::clone(&self.open),
        }
    }
}

#[test]
fn subscription_snapshot_precedes_the_feed() {
    let svc = FakeService {
        open: Arc::from(vec![Arc::new(open_event(1, "cam-a", EventKind::Motion, 1))]),
    };
    let mut sub = svc.subscribe();
    assert_eq!(sub.seq, 4);
    assert_eq!(sub.open.len(), 1);
    assert_eq!(
        block_on(is_send(sub.feed.recv())),
        Err(FeedError::Lagged(3))
    );
    let tr = block_on(sub.feed.recv()).unwrap();
    assert_eq!(
        tr.seq,
        sub.seq + 1,
        "the first transition follows the snapshot"
    );
    assert_eq!(block_on(sub.feed.recv()), Err(FeedError::Closed));
}

// ---- adversary #307 r1: stable cursor under random inserts, closes and prunes between pages ----

mod adversary_307 {
    use super::*;
    use proptest::prelude::{ProptestConfig, prop_assert, prop_assert_eq, proptest};

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]
        #[test]
        fn walk_sees_every_original_event_once_in_strict_order(
            starts in proptest::collection::vec(0i64..12, 0..25),
            page in 1usize..6,
            inserts in proptest::collection::vec((0i64..14, proptest::bool::ANY), 0..10),
            closes in proptest::collection::vec(0usize..25, 0..10),
        ) {
            let fake = Fake::default();
            for (i, s) in starts.iter().enumerate() {
                fake.put(open_event(u64::try_from(i).unwrap() + 1, "cam-a", EventKind::Motion, *s));
            }
            let original: Vec<u64> = (1..=u64::try_from(starts.len()).unwrap()).collect();
            let mut seen: Vec<(i64, u64)> = Vec::new();
            let mut cursor: Option<EventCursor> = None;
            let mut step = 0usize;
            let mut next_new = 1000u64;
            loop {
                let p = block_on(fake.list(&any(), lim(page), cursor.as_ref())).unwrap();
                prop_assert!(p.items.len() <= page);
                for e in &p.items {
                    seen.push((e.started_at().as_i64(), e.id().get()));
                }
                // Mutate between pages.
                if let Some((s, other_cam)) = inserts.get(step) {
                    next_new += 1;
                    fake.put(open_event(next_new, if *other_cam { "cam-b" } else { "cam-a" }, EventKind::Person, *s));
                }
                if let Some(c) = closes.get(step) {
                    let target = u64::try_from(*c).unwrap() + 1;
                    if let Some(e) = fake.rows().get(&id(target)).cloned()
                        && e.is_open()
                    {
                        let mut p2 = e.into_parts();
                        p2.end = EventEnd::Closed { at: p2.started_at, reason: EndReason::Stopped };
                        fake.put(Event::new(p2).unwrap());
                    }
                }
                step += 1;
                prop_assert!(step < 200, "walk terminates");
                match p.next {
                    Some(c) => cursor = Some(c),
                    None => break,
                }
            }
            for w in seen.windows(2) {
                prop_assert!(w[0] > w[1], "strictly descending, no repeats: {:?}", w);
            }
            for n in original {
                prop_assert_eq!(seen.iter().filter(|(_, i)| *i == n).count(), 1, "event {} seen once", n);
            }
        }
    }
}
