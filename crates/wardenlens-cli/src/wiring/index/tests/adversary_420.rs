//! Adversary round 1 (#420): the write deadline, the download lookup's deadline across the
//! `ENOENT` re-read, and the blocking permit poll against later asynchronous arrivals.
//!
//! Real time is only a hang guard; the lock deadline runs on the fake clock and the permit wait
//! on paused tokio time.

use std::future::Future;
use std::pin::Pin;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;
use std::task::{Context, Waker};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use wardenlens_core::config::Config;
use wardenlens_core::recording::SegmentRecord;
use wardenlens_core::storage::{SegmentIndex, Tier};
use wardenlens_storage::{LookupError, SegmentLookup, StatvfsUsage};

use super::*;
use crate::wiring::{Tuning, prepare};

type Pending =
    Pin<Box<dyn Future<Output = Result<OwnedSemaphorePermit, tokio::sync::AcquireError>> + Send>>;

/// ADR 0009 section 7 rule 1: "The closure's timed-lock deadline is `start + D - 0.5 s` (that is,
/// start + 2 s), plus the 0.5 s busy timeout, so a permit wait that has used the time leaves the
/// closure a lock wait already past (`LockTimeout`, `503` at once) and it never outlives D".
///
/// The permit wait of a write is 2.5 s, the lock deadline 2 s. A permit that arrives at 2.4 s
/// (both clocks) leaves a lock deadline already past; the write must not run (it would then run
/// its statement under a further 0.5 s busy timeout, up to 2.9 s from the start).
#[tokio::test(start_paused = true)]
async fn adv420_a_write_whose_permit_wait_used_the_lock_budget_does_not_run() {
    let fx = Fixture::new(spin);
    let mut permits: Vec<_> = (0..ADR_PERMITS)
        .map(|_| fx.index.cell.permits().try_acquire_owned().unwrap())
        .collect();
    let ran = Arc::new(AtomicBool::new(false));
    let index = fx.index.clone();
    let flag = Arc::clone(&ran);
    let write = tokio::spawn(async move {
        index
            .write(move |_| flag.store(true, Ordering::SeqCst))
            .await
    });
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    // 2.4 s pass on both clocks; then a permit frees up. The lock itself is free.
    let waited = Duration::from_millis(2400);
    tokio::time::advance(waited).await;
    fx.clock.advance(waited);
    drop(permits.pop());
    let r = write.await.unwrap();
    assert!(
        !ran.load(Ordering::SeqCst),
        "the write ran its statement although its 2 s lock deadline had passed at 2.4 s \
         (result {r:?}): with the 0.5 s busy timeout it can end at 2.9 s, past D = 2.5 s"
    );
    assert_eq!(r.err(), Some(RequestError::Unavailable));
}

/// A test lookup around the real request handle: before the second call (the re-read after
/// `ENOENT`), other requests take every permit, as concurrent traffic would.
#[derive(Debug)]
struct Crowded {
    inner: SharedIndex,
    calls: AtomicUsize,
    taken: Mutex<Vec<OwnedSemaphorePermit>>,
}

impl SegmentLookup for Crowded {
    fn get(&self, id: SegmentId) -> Result<Option<IndexedSegment>, LookupError> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 1 {
            let sem = self.inner.cell.permits();
            let mut taken = self.taken.lock().unwrap();
            while let Ok(p) = Arc::clone(&sem).try_acquire_owned() {
                taken.push(p);
            }
        }
        SegmentLookup::get(&self.inner, id)
    }
}

/// ADR 0009 section 7 rule 4: a read route's deadline is the 2 s of the lookups, and the ticket
/// asks for `503` "at the deadline". A download whose file is missing re-reads its row once;
/// each read gets a fresh 2 s, so the route can wait close to 4 s of index time before its 503.
#[tokio::test]
async fn adv420_a_download_waits_for_the_index_at_most_one_deadline_across_the_re_read() {
    // The first lookup waits for a permit until 1.9 s of fake time.
    let initial: Arc<Mutex<Vec<OwnedSemaphorePermit>>> = Arc::new(Mutex::new(Vec::new()));
    let release = Arc::clone(&initial);
    let mut kept = None;
    let fx = Fixture::new(|clock| {
        let s = Arc::new(StepSleeper::with(clock, move |now| {
            if now >= Duration::from_millis(1900) {
                release.lock().unwrap().clear();
            }
        }));
        kept = Some(Arc::clone(&s));
        s
    });
    let sleeper = kept.unwrap();
    let site = tempfile::tempdir().unwrap();
    let t = site.path().display().to_string();
    for d in ["hot", "archive"] {
        let p = site.path().join(d);
        fs::create_dir_all(&p).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let config = Config::from_toml_str(&format!(
        "[api]\nlisten = \"127.0.0.1:8080\"\n[storage]\nhot_root = \"{t}/hot\"\n\
         archive_root = \"{t}/archive\"\n[recording]\nsegment_target_secs = 10\n\
         [database]\npath = \"{t}/state/index.db\"\n[secrets]\nkey_file = \"{t}/keys/k\"\n"
    ))
    .unwrap();
    // A hot row whose file is missing: the open is ENOENT and the row is read a second time.
    let started = UnixMs::new(1_700_000_000_000).unwrap();
    let id = fx
        .background
        .clone()
        .insert(
            &SegmentRecord::new(camera(), started, 1000, 10, 30),
            Tier::Hot,
        )
        .unwrap();
    let tuning = Tuning {
        allow_same_filesystem: true,
        ..Tuning::default()
    };
    let prepared = prepare(&config, &fx.background, &fx.index, StatvfsUsage, &tuning)
        .await
        .unwrap_or_else(|e| panic!("prepare: {e}"));
    let files = prepared.files.with_lookup(Arc::new(Crowded {
        inner: fx.index.clone(),
        calls: AtomicUsize::new(0),
        taken: Mutex::new(Vec::new()),
    }));
    {
        let mut held = initial.lock().unwrap();
        for _ in 0..ADR_PERMITS {
            held.push(fx.index.cell.permits().try_acquire_owned().unwrap());
        }
    }
    let start = fx.clock.now();
    let before = sleeper.steps().len();
    let r = tokio::time::timeout(
        HANG,
        tokio::task::spawn_blocking(move || files.open_segment(id).map(|_| ())),
    )
    .await
    .expect("hang guard")
    .unwrap();
    let waited = total(&sleeper.steps()[before..]);
    assert_eq!(r.err(), Some(SegmentOpenError::IndexUnavailable));
    let elapsed = fx.clock.now().checked_sub(start).unwrap();
    assert!(
        elapsed <= Duration::from_secs(2),
        "the download waited {waited:?} of index time before its 503 (fake clock {elapsed:?}), \
         more than the 2 s read deadline"
    );
}

fn total(steps: &[Duration]) -> Duration {
    steps.iter().sum()
}

/// A download's row lookup polls the permits with `try_acquire`; the asynchronous readers queue
/// in tokio's FIFO semaphore, which hands every released permit to a queued waiter first. A
/// download that started waiting before them is passed over by every later reader: here 16
/// permits are released during its 2 s, each just after a newer reader queued, and it never gets
/// one.
#[tokio::test]
async fn adv420_a_download_lookup_that_waits_first_is_not_passed_over_by_later_readers() {
    let held: Arc<Mutex<Vec<OwnedSemaphorePermit>>> = Arc::new(Mutex::new(Vec::new()));
    let queued: Arc<Mutex<Vec<Pending>>> = Arc::new(Mutex::new(Vec::new()));
    let sem_slot: Arc<OnceLock<Arc<Semaphore>>> = Arc::new(OnceLock::new());
    let (h, q, s) = (
        Arc::clone(&held),
        Arc::clone(&queued),
        Arc::clone(&sem_slot),
    );
    let fx = Fixture::new(move |clock| {
        Arc::new(StepSleeper::with(clock, move |_| {
            let mut h = h.lock().unwrap();
            if h.is_empty() {
                return;
            }
            // A newer reader arrives and queues for a permit; then a permit is released.
            let sem = s.get().unwrap();
            let mut f: Pending = Box::pin(Arc::clone(sem).acquire_owned());
            let mut cx = Context::from_waker(Waker::noop());
            assert!(f.as_mut().poll(&mut cx).is_pending());
            q.lock().unwrap().push(f);
            h.pop();
        }))
    });
    sem_slot.set(fx.index.cell.permits()).unwrap();
    {
        let mut h = held.lock().unwrap();
        for _ in 0..ADR_PERMITS {
            h.push(fx.index.cell.permits().try_acquire_owned().unwrap());
        }
    }
    let index = fx.index.clone();
    let r = tokio::time::timeout(
        HANG,
        tokio::task::spawn_blocking(move || SegmentLookup::get(&index, SegmentId::new(1))),
    )
    .await
    .expect("hang guard")
    .unwrap();
    let released = ADR_PERMITS - held.lock().unwrap().len();
    assert_eq!(
        r,
        Ok(None),
        "{released} permits were released while the download waited first; all went to readers \
         that queued after it"
    );
    queued.lock().unwrap().clear();
}
