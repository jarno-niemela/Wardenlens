//! Adversarial tests of #395 (downloads in the shared transfer mechanism) over the public API:
//! the per-connection budget a configured `LiveSettings` sets, the global cap's `Retry-After`
//! (ADR 0008 section 7), and the slow-reader floor against a reader that takes every byte the
//! server offers. Synthetic data only; time is tokio's paused clock, and the real clock is used
//! only as a hang guard in the gated blocking read.

use std::collections::HashMap;
use std::future::Future;
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Response, StatusCode, header};
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;
use wardenlens_api::token::Token;
use wardenlens_api::{
    ConnectionControl, LiveSettings, ShutdownSignal, connection_control, with_live,
};
use wardenlens_core::live::LiveLimits;
use wardenlens_core::storage::{
    MemorySegmentFiles, OpenedSegment, SegmentFiles, SegmentId, SegmentOpenError, Tier,
};
use wardenlens_core::token_store::{TokenId, TokenRecord, TokenStore, TokenStoreError};
use wardenlens_core::user::Role;

use super::common;
use super::support::{Dir, Hub, NoStatus, NoStorage, limits, request};

const FILE: &str = "/api/v1/recordings/1/file";

#[derive(Default)]
struct Toks {
    records: Mutex<HashMap<String, TokenRecord>>,
}

impl TokenStore for Toks {
    fn find(
        &self,
        id: &TokenId,
    ) -> impl Future<Output = Result<Option<TokenRecord>, TokenStoreError>> + Send {
        std::future::ready(Ok(self.records.lock().unwrap().get(id.as_str()).cloned()))
    }
}

impl Toks {
    fn add(&self) -> String {
        let token = Token::generate().unwrap();
        self.records.lock().unwrap().insert(
            token.id().as_str().to_owned(),
            TokenRecord {
                digest: token.secret().digest(),
                revoked: false,
                role: Role::Viewer,
            },
        );
        format!("Bearer {}", token.expose())
    }
}

fn pattern(n: usize) -> Vec<u8> {
    (0..n).map(|i| u8::try_from(i % 251).unwrap()).collect()
}

fn app_with<F>(files: F, live: Option<LiveLimits>) -> (Router, Arc<Toks>)
where
    F: SegmentFiles + Send + Sync + 'static,
    F::Handle: 'static,
{
    let toks = Arc::new(Toks::default());
    let app = wardenlens_api::router(
        Arc::clone(&toks),
        Dir {
            delay: Duration::ZERO,
        },
        NoStatus,
        NoStorage,
        common::NoLister,
        files,
    );
    let app = match live {
        Some(l) => with_live(
            app,
            LiveSettings::new(Hub::default(), l, ShutdownSignal::never()),
        ),
        None => app,
    };
    (app, toks)
}

async fn get(
    app: &Router,
    auth: &str,
    uri: &str,
    control: Option<&ConnectionControl>,
) -> Response<Body> {
    let mut req = request(Method::GET, uri, Some(auth));
    if let Some(c) = control {
        req.extensions_mut().insert(c.clone());
    }
    app.clone().oneshot(req).await.unwrap()
}

fn memory_file(bytes: &[u8]) -> MemorySegmentFiles {
    let files = MemorySegmentFiles::new();
    files.insert(SegmentId::new(1), Tier::Hot, bytes);
    files
}

// ---- the configured per-connection budget ----------------------------------------------------

/// AC 1 of #395: a download takes one slot of `live.max_media_streams_per_connection`. With the
/// live settings configured to a budget of 3, the fourth download on one connection must be `503
/// connection_busy`; the live route of the same router counts the same connection against 3.
#[tokio::test(start_paused = true)]
async fn a_download_counts_against_the_configured_live_budget() {
    let budget = 3u32;
    let live = limits(|l| {
        l.max_media_streams_per_connection = budget;
        l.max_live_streams_per_connection = Some(1);
    });
    let (app, toks) = app_with(memory_file(&pattern(500_000)), Some(live));
    let auth = toks.add();
    let (control, _end) = connection_control(Duration::from_secs(120));
    let mut held = Vec::new();
    for i in 0..budget {
        let resp = get(&app, &auth, FILE, Some(&control)).await;
        assert_eq!(resp.status(), StatusCode::OK, "download {i}");
        held.push(resp);
    }
    // The live route agrees the connection is full ...
    let live_resp = get(&app, &auth, "/api/v1/cameras/cam-a/live", Some(&control)).await;
    assert_eq!(live_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    // ... and so must the download route.
    let over = get(&app, &auth, FILE, Some(&control)).await;
    assert_eq!(
        over.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "a download past the configured budget of {budget} was admitted"
    );
    drop(held);
}

// ---- the global cap --------------------------------------------------------------------------

/// ADR 0008 section 7: over a global cap the answer is `503` with `Retry-After: 5`, as for the
/// per-principal `429` (and as the live route answers its own global cap).
#[tokio::test(start_paused = true)]
async fn the_global_download_cap_answers_retry_after_5() {
    let (app, toks) = app_with(memory_file(&pattern(500_000)), None);
    let (a, b, c) = (toks.add(), toks.add(), toks.add());
    let mut held = Vec::new();
    for who in [&a, &b] {
        for _ in 0..4 {
            let resp = get(&app, who, FILE, None).await;
            assert_eq!(resp.status(), StatusCode::OK);
            held.push(resp);
        }
    }
    let full = get(&app, &c, FILE, None).await;
    assert_eq!(full.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        full.headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()),
        Some("5")
    );
    drop(held);
}

// ---- the floor measures the reader, not the server -------------------------------------------

/// A gate shared by the test and the blocking read: the read at or past `at` waits until opened.
#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    wake: Condvar,
    blocked: AtomicBool,
}

struct GatedHandle {
    inner: Cursor<Vec<u8>>,
    at: u64,
    gate: Arc<Gate>,
}

impl Read for GatedHandle {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.inner.position() >= self.at {
            let mut open = self.gate.open.lock().unwrap();
            self.gate.blocked.store(true, Ordering::SeqCst);
            // Hang guard on the real clock only; the test opens the gate long before.
            while !*open {
                let (next, timed_out) = self
                    .gate
                    .wake
                    .wait_timeout(open, Duration::from_secs(60))
                    .unwrap();
                open = next;
                if timed_out.timed_out() {
                    break;
                }
            }
        }
        self.inner.read(buf)
    }
}

impl Seek for GatedHandle {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

struct GatedFiles {
    bytes: Vec<u8>,
    at: u64,
    gate: Arc<Gate>,
}

impl SegmentFiles for GatedFiles {
    type Handle = GatedHandle;

    fn open_segment(&self, _id: SegmentId) -> Result<OpenedSegment<GatedHandle>, SegmentOpenError> {
        OpenedSegment::from_handle(
            GatedHandle {
                inner: Cursor::new(self.bytes.clone()),
                at: self.at,
                gate: Arc::clone(&self.gate),
            },
            Tier::Archive,
        )
    }
}

/// The slow-reader floor bounds a **reader**: "in every window the reader must take at least
/// 256 KiB". A client that takes every frame the moment it is offered is not a slow reader. When
/// the server itself is slow (one read of the archive tier takes 31 s: a spun-down disk, a busy
/// NAS), the floor must not cut that client, let alone abort its whole connection (R9: every
/// other stream of the browser on that connection goes with it).
#[tokio::test(start_paused = true)]
async fn a_fast_reader_is_not_cut_when_the_server_read_is_slow() {
    let data = pattern(1024 * 1024);
    let gate = Arc::new(Gate::default());
    let files = GatedFiles {
        bytes: data.clone(),
        at: 128 * 1024,
        gate: Arc::clone(&gate),
    };
    let (app, toks) = app_with(files, None);
    let auth = toks.add();
    let (control, end) = connection_control(Duration::from_secs(120));
    let aborted = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&aborted);
    let mut signal = end.signal();
    drop(tokio::spawn(async move {
        signal.aborted().await;
        flag.store(true, Ordering::SeqCst);
    }));
    let mut resp = get(&app, &auth, FILE, Some(&control)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let mut got = Vec::new();
    // The client takes what is offered at once: the first two chunks.
    for _ in 0..2 {
        let f = resp.body_mut().frame().await.unwrap().unwrap();
        got.extend_from_slice(&f.into_data().unwrap());
    }
    // The pump is now in the slow read.
    for _ in 0..10_000 {
        if gate.blocked.load(Ordering::SeqCst) {
            break;
        }
        tokio::task::spawn_blocking(|| ()).await.unwrap();
        tokio::task::yield_now().await;
    }
    assert!(
        gate.blocked.load(Ordering::SeqCst),
        "the read never started"
    );
    tokio::time::advance(Duration::from_secs(31)).await;
    {
        let mut open = gate.open.lock().unwrap();
        *open = true;
        gate.wake.notify_all();
    }
    let mut failed = false;
    while let Some(frame) = resp.body_mut().frame().await {
        let Ok(f) = frame else {
            failed = true;
            break;
        };
        got.extend_from_slice(&f.into_data().unwrap());
    }
    assert!(
        !aborted.load(Ordering::SeqCst),
        "a reader that took every byte offered had its connection aborted"
    );
    assert!(!failed, "the body was truncated at {} bytes", got.len());
    assert_eq!(got.len(), data.len());
    drop(end);
}

// ---- readers at and just under the floor -----------------------------------------------------

async fn read_at_pace(period: Duration, size: usize) -> (bool, bool, usize) {
    let (app, toks) = app_with(memory_file(&pattern(size)), None);
    let auth = toks.add();
    let (control, end) = connection_control(Duration::from_secs(120));
    let aborted = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&aborted);
    let mut signal = end.signal();
    drop(tokio::spawn(async move {
        signal.aborted().await;
        flag.store(true, Ordering::SeqCst);
    }));
    let mut resp = get(&app, &auth, FILE, Some(&control)).await;
    let mut got = 0usize;
    let mut failed = false;
    while let Some(frame) = resp.body_mut().frame().await {
        let Ok(f) = frame else {
            failed = true;
            break;
        };
        got += f.into_data().unwrap().len();
        // Let the pump's blocking read and its send land before the clock moves, so the real
        // speed of the blocking pool does not decide which window a chunk counts in.
        for _ in 0..20 {
            tokio::task::spawn_blocking(|| ()).await.unwrap();
            tokio::task::yield_now().await;
        }
        tokio::time::advance(period).await;
    }
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    let was = aborted.load(Ordering::SeqCst);
    drop(end);
    (failed, was, got)
}

/// A reader exactly at the floor (four 64 KiB frames per 30 s window, ticks landing on the window
/// boundaries) is never cut, and one just under it (three per window) is.
#[tokio::test(start_paused = true)]
async fn a_reader_at_the_floor_finishes_and_one_just_under_is_cut() {
    let size = 2 * 1024 * 1024;
    let (failed, aborted, got) = read_at_pace(Duration::from_millis(7_500), size).await;
    assert!(!failed && !aborted, "at the floor: cut after {got} bytes");
    assert_eq!(got, size);
    let (failed, aborted, got) = read_at_pace(Duration::from_secs(10), size).await;
    assert!(failed && aborted, "under the floor: not cut ({got} bytes)");
    assert!(got < size);
}
