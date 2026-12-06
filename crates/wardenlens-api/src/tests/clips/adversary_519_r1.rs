//! Adversary tests, round 1, for the clip idle-timeout test fix (#519). Synthetic data only; the
//! tokio clock is paused and moved only by the test. A read of the fake can be held at a gate
//! (a condvar the test opens), which stands in for a loaded blocking pool without any sleep.

use std::sync::Condvar;
use std::sync::atomic::AtomicBool;

use super::*;

/// Holds every read at or after `from` until the test opens it.
struct Gate {
    from: u64,
    /// Planning reads pass; the pump's reads are held once the test arms the gate.
    armed: AtomicBool,
    open: Mutex<bool>,
    cv: Condvar,
    /// A read is waiting at the gate.
    waiting: AtomicBool,
    /// Reads past the gate that have returned.
    passed: AtomicUsize,
}

impl Gate {
    fn new(from: u64) -> Arc<Self> {
        Arc::new(Self {
            from,
            armed: AtomicBool::new(false),
            open: Mutex::new(false),
            cv: Condvar::new(),
            waiting: AtomicBool::new(false),
            passed: AtomicUsize::new(0),
        })
    }

    fn release(&self) {
        *self.open.lock().unwrap() = true;
        self.cv.notify_all();
    }
}

struct GatedFile {
    inner: MemFile,
    gate: Arc<Gate>,
}

impl Read for GatedFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.gate.armed.load(Ordering::SeqCst) && self.inner.cur.position() >= self.gate.from {
            let mut open = self.gate.open.lock().unwrap();
            self.gate.waiting.store(true, Ordering::SeqCst);
            while !*open {
                open = self.gate.cv.wait(open).unwrap();
            }
            drop(open);
            let n = self.inner.read(buf);
            self.gate.passed.fetch_add(1, Ordering::SeqCst);
            return n;
        }
        self.inner.read(buf)
    }
}

impl Seek for GatedFile {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

struct GatedFiles(Arc<Files>, Arc<Gate>);

impl SegmentFiles for GatedFiles {
    type Handle = GatedFile;

    fn open_segment(&self, id: SegmentId) -> Result<OpenedSegment<GatedFile>, SegmentOpenError> {
        let opened = SharedFiles(Arc::clone(&self.0)).open_segment(id)?;
        let tier = opened.tier();
        OpenedSegment::from_handle(
            GatedFile {
                inner: opened.into_handle(),
                gate: Arc::clone(&self.1),
            },
            tier,
        )
    }
}

/// The clip environment of the parent module, with reads of the first fragment held at a gate.
fn gated_env(bytes: Vec<u8>) -> (Env, Arc<Gate>) {
    let table = fragment_table(&mut SliceSource(&bytes), None).unwrap();
    let gate = Gate::new(table.fragments[0].offset);
    let store = Arc::new(FakeStore::default());
    let token = Token::generate().unwrap();
    store.add(&token, false);
    let files = Arc::new(Files::new());
    let lister = Arc::new(ClipLister::default());
    let events = Arc::new(ClipEvents::default());
    let now = Arc::new(AtomicI64::new(NOW));
    let directory = FakeDirectory {
        cameras: vec![camera("cam-1")],
        ..FakeDirectory::default()
    };
    let app = build(
        Arc::clone(&store),
        directory,
        FakeStatus::default(),
        FakeStorage::default(),
        SharedLister(Arc::clone(&lister)),
        GatedFiles(Arc::clone(&files), Arc::clone(&gate)),
        Limits {
            download_idle: IDLE,
            ..LIMITS
        },
    );
    let settings = ClipSettings::new(ClipLimits::default(), Arc::new(TestClock(Arc::clone(&now))))
        .with_events(SharedEvents(Arc::clone(&events)));
    let e = Env {
        app: with_clips(app, settings),
        auth: format!("Bearer {}", token.expose()),
        files,
        lister,
        events,
        now,
        store,
    };
    e.put(1, Tier::Hot, T0, bytes, 3_000);
    (e, gate)
}

/// Runs the blocking pool and the ready tasks until `done` holds. Time does not move.
async fn until(mut done: impl FnMut() -> bool) {
    for _ in 0..10_000 {
        if done() {
            return;
        }
        tokio::task::spawn_blocking(|| ()).await.unwrap();
        tokio::task::yield_now().await;
    }
    panic!("the condition never held");
}

/// Lets the runtime go idle: the paused clock only auto-advances once no task is ready and no
/// blocking task runs, so when this returns every pump has armed its timer. Costs 1 ms of paused
/// time.
async fn quiesce() {
    tokio::time::sleep(Duration::from_millis(1)).await;
}

/// The idle clock starts when a chunk starts waiting, not when the response is made: a pump
/// whose fragment read took almost the whole timeout is not cut at the response's IDLE, and is
/// cut exactly one IDLE after it blocked.
#[tokio::test(start_paused = true)]
async fn the_idle_clock_starts_when_the_chunk_starts_waiting() {
    let (e, gate) = gated_env(fat(3, 300_000));
    let resp = e.clip(T0, T0 + 3_000).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        gate.passed.load(Ordering::SeqCst),
        0,
        "the pump has not read the fragment yet"
    );
    gate.armed.store(true, Ordering::SeqCst);
    until(|| gate.waiting.load(Ordering::SeqCst)).await;
    tokio::time::advance(IDLE.checked_sub(Duration::from_millis(1)).unwrap()).await;
    gate.release();
    until(|| gate.passed.load(Ordering::SeqCst) > 0).await;
    // Every pump is now blocked on a full slot with its timer armed (1 ms of paused time).
    quiesce().await;
    assert_eq!(e.files.open_handles(), 1, "not cut at the response's IDLE");
    tokio::time::advance(IDLE.checked_sub(Duration::from_millis(2)).unwrap()).await;
    settle().await;
    assert_eq!(
        e.files.open_handles(),
        1,
        "not cut a millisecond before its own IDLE"
    );
    tokio::time::advance(Duration::from_millis(2)).await;
    until(|| e.files.open_handles() == 0).await;
    drop(resp);
}

/// The original scenario (#308) with a deterministic quiesce instead of `settle` before the
/// first advance: the pump has armed its timer whatever the host load, so both the "not before"
/// and the "cut after" assertions are exact.
#[tokio::test(start_paused = true)]
async fn a_stalled_reader_is_cut_at_the_idle_timeout_whatever_the_pool_timing() {
    let e = env();
    e.put(1, Tier::Hot, T0, fat(3, 300_000), 3_000);
    let resp = e.clip(T0, T0 + 3_000).await;
    assert_eq!(resp.status(), StatusCode::OK);
    quiesce().await;
    tokio::time::advance(IDLE.checked_sub(Duration::from_millis(2)).unwrap()).await;
    settle().await;
    assert_eq!(
        e.files.open_handles(),
        1,
        "not cut a millisecond before the timeout"
    );
    tokio::time::advance(Duration::from_millis(2)).await;
    until(|| e.files.open_handles() == 0).await;
    drop(resp);
}
