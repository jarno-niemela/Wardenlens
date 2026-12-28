//! #315: the event ports on the request-path handle. Each call goes through the permit and timed
//! lock helpers (so a wedged index answers `Unavailable` instead of waiting), the bulk calls give
//! each statement its own lock acquisition, and every index error maps to one writer class.

use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    Change, EndReason, Event, EventCursor, EventEnd, EventFilter, EventId, EventKind, EventLimit,
    EventListError, EventLister, EventParts, EventSource, EventSources, EventStore, PrunePolicy,
    Transition,
};
use wardenlens_index::{CursorFault, IndexError};

use super::*;
use crate::wiring::index::events::{EventStoreError, request_error, store_fault};

const T: i64 = 1_700_000_000_000;

fn event(id: u64, start: i64, end: Option<i64>) -> Event {
    let (end, updated) = match end {
        None => (EventEnd::Open, start),
        Some(at) => (
            EventEnd::Closed {
                at: UnixMs::new(at).unwrap(),
                reason: EndReason::Stopped,
            },
            at,
        ),
    };
    Event::new(EventParts {
        id: EventId::new(id).unwrap(),
        camera: CameraId::new("cam-a").unwrap(),
        kind: EventKind::Motion,
        sources: EventSources::of(EventSource::Onvif),
        started_at: UnixMs::new(start).unwrap(),
        end,
        updated_at: UnixMs::new(updated).unwrap(),
        verdict: wardenlens_core::events::Verdict::None,
    })
    .unwrap()
}

fn tr(e: Event) -> Transition {
    Transition {
        seq: 1,
        change: Change::Updated,
        event: e,
    }
}

/// TEST-9 / P6: every `IndexError` the writer can meet, mapped to the one class that decides
/// whether it retries (transient) or drops the entry (permanent).
#[test]
fn every_index_error_maps_to_one_writer_class() {
    use std::io::ErrorKind;
    let cases: [(IndexError, EventStoreError); 9] = [
        (
            IndexError::Constraint { op: "apply event" },
            EventStoreError::Permanent,
        ),
        (
            IndexError::InvalidRecord { field: "id" },
            EventStoreError::Permanent,
        ),
        (
            IndexError::CorruptRow {
                id: 1,
                field: "kind",
            },
            EventStoreError::Permanent,
        ),
        (
            IndexError::Busy { op: "apply event" },
            EventStoreError::Unavailable,
        ),
        (
            IndexError::Sqlite {
                op: "apply event",
                code: None,
            },
            EventStoreError::Unavailable,
        ),
        (
            IndexError::Io {
                op: "apply event",
                kind: ErrorKind::StorageFull,
            },
            EventStoreError::Unavailable,
        ),
        (IndexError::Duplicate, EventStoreError::Failed),
        (IndexError::NotAnIndex, EventStoreError::Failed),
        (
            IndexError::InvalidCursor(CursorFault::Malformed),
            EventStoreError::Failed,
        ),
    ];
    for (error, class) in cases {
        assert_eq!(store_fault(&error), class, "{error:?}");
    }
    assert!(EventStoreError::Permanent.is_permanent());
    assert!(!EventStoreError::Unavailable.is_permanent());
    assert!(!EventStoreError::Failed.is_permanent());
}

#[tokio::test]
async fn the_store_round_trips_through_the_handle() {
    let fx = Fixture::new(spin);
    let idx = &fx.index;
    // apply and apply_batch, then recover_open closes what is open as restart.
    idx.apply(&tr(event(1, T, None))).await.unwrap();
    idx.apply_batch(&[
        tr(event(2, T + 10, None)),
        tr(event(3, T + 20, Some(T + 30))),
    ])
    .await
    .unwrap();
    let n = idx
        .recover_open(UnixMs::new(T + 100).unwrap())
        .await
        .unwrap();
    assert_eq!(n, 2, "ids 1 and 2 were open");
    let one = EventLister::get(idx, EventId::new(1).unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(one.end_reason(), Some(EndReason::Restart));
    // next_id is above everything stored.
    assert_eq!(idx.next_id().await.unwrap().get(), 4);
    // touch, sweep and prune answer.
    idx.touch(&[EventId::new(3).unwrap()], UnixMs::new(T + 50).unwrap())
        .await
        .unwrap();
    assert_eq!(
        idx.sweep_orphans(&[], UnixMs::new(T + 1_000_000).unwrap())
            .await
            .unwrap(),
        0
    );
    let report = idx
        .prune(&PrunePolicy::default(), UnixMs::new(T).unwrap())
        .await
        .unwrap();
    assert_eq!(report, wardenlens_core::events::PruneReport::default());
    // The lister: newest first, with a limit and a cursor.
    let filter = EventFilter::new(None, &[], None, None).unwrap();
    let limit = EventLimit::new(2).unwrap();
    let page = EventLister::list(idx, &filter, limit, None).await.unwrap();
    let ids: Vec<u64> = page.items.iter().map(|e| e.id().get()).collect();
    assert_eq!(ids, [3, 2]);
    let next = page.next.clone().unwrap();
    let page2 = EventLister::list(idx, &filter, limit, Some(&next))
        .await
        .unwrap();
    assert_eq!(page2.items.len(), 1);
}

#[tokio::test]
async fn a_bad_cursor_is_invalid_and_a_refused_row_is_permanent() {
    let fx = Fixture::new(spin);
    let bogus = EventCursor::from_token("not-a-cursor".to_owned()).unwrap();
    let r = EventLister::list(
        &fx.index,
        &EventFilter::new(None, &[], None, None).unwrap(),
        EventLimit::new(5).unwrap(),
        Some(&bogus),
    )
    .await;
    assert_eq!(r.err(), Some(EventListError::InvalidCursor));
    // A close more than an hour after the stored start breaks a CHECK: permanent, nothing written.
    fx.index.apply(&tr(event(1, T, None))).await.unwrap();
    let bad = event(1, T + 10, Some(T + 3_600_010));
    let r = fx.index.apply(&tr(bad)).await;
    assert_eq!(r.err(), Some(EventStoreError::Permanent));
}

/// A wedged index answers `Unavailable` at the lock deadline instead of waiting: the writer
/// retries; the API reads fail, they do not hang.
#[tokio::test]
async fn a_wedged_index_is_unavailable_for_the_store_and_failed_for_the_lister() {
    let mut kept = None;
    let fx = Fixture::new(|clock| {
        let s = Arc::new(StepSleeper::new(clock));
        kept = Some(Arc::clone(&s));
        s
    });
    let held = fx.background.lock_background();
    let r = fx.index.apply(&tr(event(1, T, None))).await;
    assert_eq!(r.err(), Some(EventStoreError::Unavailable));
    let r = fx.index.apply_batch(&[tr(event(1, T, None))]).await;
    assert_eq!(r.err(), Some(EventStoreError::Unavailable));
    let r = EventLister::get(&fx.index, EventId::new(1).unwrap()).await;
    assert_eq!(r.err(), Some(EventListError::Failed));
    drop(held);
    assert_eq!(fx.outstanding(), 0, "every closure ended");
}

/// The sweep closes a stale open row nothing keeps as `abandoned`, in steps of its own, and leaves
/// a kept row and a fresh one alone; the prune applies the per-camera cap through the handle.
#[tokio::test]
async fn the_sweep_and_the_prune_work_through_the_handle() {
    let fx = Fixture::new(spin);
    let idx = &fx.index;
    idx.apply(&tr(event(1, T, None))).await.unwrap();
    idx.apply(&tr(event(2, T + 1, None))).await.unwrap();
    let now = UnixMs::new(T + 200_000).unwrap();
    idx.apply(&tr(event(3, T + 199_000, None))).await.unwrap();
    let kept = [EventId::new(2).unwrap()];
    assert_eq!(idx.sweep_orphans(&kept, now).await.unwrap(), 1);
    let get = |id| EventLister::get(idx, EventId::new(id).unwrap());
    assert_eq!(
        get(1).await.unwrap().unwrap().end_reason(),
        Some(EndReason::Abandoned)
    );
    assert!(get(2).await.unwrap().unwrap().is_open(), "kept");
    assert!(get(3).await.unwrap().unwrap().is_open(), "fresh");

    // 150 more closed rows of the camera, against a cap of 100.
    let batch: Vec<Transition> = (10..160)
        .map(|i| {
            tr(event(
                i,
                T + i64::try_from(i).unwrap() * 10,
                Some(T + i64::try_from(i).unwrap() * 10 + 5),
            ))
        })
        .collect();
    idx.apply_batch(&batch).await.unwrap();
    let policy = PrunePolicy::new(100).unwrap();
    let report = idx.prune(&policy, now).await.unwrap();
    // 153 rows (151 closed, 2 open) against a cap of 100: the 53 oldest closed rows go.
    assert_eq!(
        (report.recording_rule, report.camera_cap, report.backstop),
        (0, 53, 0)
    );
    assert!(
        get(2).await.unwrap().unwrap().is_open(),
        "an open event is never pruned"
    );
}

/// `recover_open` goes on until a statement closes fewer than a full batch: 300 open rows take
/// two statements (250 and 50), every one of them closed and counted.
#[tokio::test]
async fn recover_open_closes_more_than_one_statement_of_rows() {
    let fx = Fixture::new(spin);
    let batch: Vec<Transition> = (1..=300)
        .map(|i| tr(event(i, T + i64::try_from(i).unwrap(), None)))
        .collect();
    fx.index.apply_batch(&batch).await.unwrap();
    let n = fx
        .index
        .recover_open(UnixMs::new(T + 1_000).unwrap())
        .await
        .unwrap();
    assert_eq!(n, 300);
    assert_eq!(
        fx.index
            .recover_open(UnixMs::new(T + 1_000).unwrap())
            .await
            .unwrap(),
        0
    );
    let last = EventLister::get(&fx.index, EventId::new(300).unwrap())
        .await
        .unwrap()
        .unwrap();
    assert!(!last.is_open());
}

/// P6: a request that never ran or did not finish maps to one class each.
#[test]
fn a_request_that_did_not_answer_maps_to_a_transient_class() {
    assert_eq!(
        request_error(RequestError::Unavailable),
        EventStoreError::Unavailable
    );
    assert_eq!(request_error(RequestError::Failed), EventStoreError::Failed);
    // Neither is permanent: the writer retries both.
    assert!(!request_error(RequestError::Unavailable).is_permanent());
    assert!(!request_error(RequestError::Failed).is_permanent());
}

/// A closure on the blocking pool outlives the future that started it, and holds the index with
/// it. `quiesce` waits for it (and says `false` while it runs), so that once every handle is
/// dropped the file can be opened afresh. Repeated: the closure releases its handle on the cell
/// before its permits, so the first `quiesce` that answers `true` leaves no race with the drop.
#[tokio::test(flavor = "multi_thread")]
async fn quiesce_waits_for_an_abandoned_closure_and_the_index_is_then_reopenable() {
    for _ in 0..20 {
        let Fixture {
            _dir: dir,
            index,
            background,
            ..
        } = Fixture::new(spin);
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let caller = index.clone();
        let call = tokio::spawn(async move {
            let _ = caller
                .write(move |_| {
                    let _ = gate.recv();
                })
                .await;
        });
        until("the closure runs", || {
            index.cell.outstanding().current.load(Ordering::SeqCst) == 1
        })
        .await;
        // The caller goes away (as a store call abandoned at a deadline does); the closure stays.
        call.abort();
        let _ = call.await;
        // The closure cannot end before the release below, so this is false whatever the speed
        // of the host; the short limit is only how long the test waits to learn it.
        assert!(!index.cell.quiesce(Duration::from_millis(20)).await);
        release.send(()).unwrap();
        assert!(index.cell.quiesce(HANG).await, "the closure ended");
        drop(index);
        drop(background);
        let reopened = Index::open(&dir.path().join("state/index.db"));
        assert!(reopened.is_ok(), "no handle is left: {:?}", reopened.err());
    }
}

/// Start-up through the handle: the verdicts of a crash are reset in as many statements as it takes,
/// and retention reports the filtered events it deleted (#819).
#[tokio::test]
async fn the_recovery_resets_unwatched_verdicts_and_the_prune_reports_filtered_events() {
    use wardenlens_core::events::{FilterReason, Verdict};
    let fx = Fixture::new(spin);
    let judged = |id: u64, end: i64, verdict| {
        let mut parts = event(id, end - 10, Some(end)).into_parts();
        parts.verdict = verdict;
        tr(Event::new(parts).unwrap())
    };
    let filtered = Verdict::Filtered(FilterReason::Streak);
    // 300 pending ones, 30 filtered ones that are too old to reset, and the newest one.
    let pending = (1..=300).map(|id| judged(id, T, Verdict::Pending));
    let old = (301..=330).map(|id| judged(id, T + 1_000, filtered));
    let batch: Vec<Transition> = pending
        .chain(old)
        .chain([judged(331, T + 200_000, filtered)])
        .collect();
    fx.index.apply_batch(&batch).await.unwrap();
    let now = UnixMs::new(T + 201_000).unwrap();
    assert_eq!(
        fx.index.recover_open(now).await.unwrap(),
        0,
        "none was open"
    );
    let verdict = async |id| {
        let e = EventLister::get(&fx.index, EventId::new(id).unwrap()).await;
        e.unwrap().unwrap().verdict()
    };
    for (id, want) in [
        (1, Verdict::None),
        (300, Verdict::None),
        (301, filtered),
        (330, filtered),
        (331, Verdict::None),
    ] {
        assert_eq!(verdict(id).await, want, "{id}");
    }
    // Nothing newer is stored, but the second start knows the time of the first.
    fx.index.recover_open(now).await.unwrap();
    assert_eq!(verdict(330).await, filtered);
    let report = fx.index.prune(&PrunePolicy::default(), now).await.unwrap();
    assert_eq!((report.filtered, report.camera_cap), (10, 0));
}
