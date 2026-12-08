//! Adversarial tests of #598 over the public API: the limits a serve config sets reach the
//! download route through `with_live` (the one value live and the transfers read). Synthetic data
//! only; time is tokio's paused clock.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Response, StatusCode};
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;
use wardenlens_api::token::Token;
use wardenlens_api::{
    ConnectionControl, LiveSettings, ShutdownSignal, connection_control, with_live,
};
use wardenlens_core::config::Config;
use wardenlens_core::live::LiveLimits;
use wardenlens_core::storage::{MemorySegmentFiles, SegmentId, Tier};
use wardenlens_core::token_store::{TokenId, TokenRecord, TokenStore, TokenStoreError};
use wardenlens_core::user::Role;

use super::common;
use super::support::{Dir, Hub, NoStatus, NoStorage, request};

const FILE: &str = "/api/v1/recordings/1/file";
const LIVE: &str = "/api/v1/cameras/cam-a/live";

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

fn configured(extra_api: &str, extra: &str) -> LiveLimits {
    let text = format!(
        "[api]\nlisten = \"127.0.0.1:8080\"\n{extra_api}\n[storage]\nhot_root = \"/srv/wardenlens/hot\"\n\
         archive_root = \"/srv/wardenlens/archive\"\n[recording]\n[database]\n\
         path = \"/srv/wardenlens/state/index.db\"\n[secrets]\n\
         key_file = \"/srv/wardenlens/state/secrets.key\"\n{extra}\n"
    );
    Config::from_toml_str(&text).unwrap().live_limits()
}

fn app(size: usize, live: LiveLimits) -> (Router, Arc<Toks>) {
    let toks = Arc::new(Toks::default());
    let files = MemorySegmentFiles::new();
    let bytes: Vec<u8> = (0..size).map(|i| u8::try_from(i % 251).unwrap()).collect();
    files.insert(SegmentId::new(1), Tier::Hot, &bytes);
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
    let app = with_live(
        app,
        LiveSettings::new(Hub::default(), live, ShutdownSignal::never()),
    );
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

/// Reads the body at a steady 64 KiB per second (far above the 8.5 KiB/s floor); returns whether
/// the body failed, whether the connection was aborted, the bytes read and the second at which the connection was aborted.
async fn read_fast(app: &Router, auth: &str) -> (bool, bool, usize, u64) {
    let (control, end) = connection_control(Duration::from_secs(120));
    let aborted = Arc::new(AtomicBool::new(false));
    let at = Arc::new(Mutex::new(None));
    let flag = Arc::clone(&aborted);
    let when = Arc::clone(&at);
    let start = tokio::time::Instant::now();
    let mut signal = end.signal();
    drop(tokio::spawn(async move {
        signal.aborted().await;
        *when.lock().unwrap() = Some(start.elapsed().as_secs());
        flag.store(true, Ordering::SeqCst);
    }));
    let mut resp = get(app, auth, FILE, Some(&control)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let mut got = 0usize;
    let mut failed = false;
    while let Some(frame) = resp.body_mut().frame().await {
        let Ok(f) = frame else {
            failed = true;
            break;
        };
        got += f.into_data().map_or(0, |d| d.len());
        for _ in 0..20 {
            tokio::task::spawn_blocking(|| ()).await.unwrap();
            tokio::task::yield_now().await;
        }
        tokio::time::advance(Duration::from_secs(1)).await;
    }
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    let secs = at.lock().unwrap().unwrap_or(u64::MAX);
    let was = aborted.load(Ordering::SeqCst);
    drop(end);
    (failed, was, got, secs)
}

/// `api.max_transfer_secs = 60` from the config cuts a download that keeps well above the floor
/// at about 60 s; the same download under the default (3600 s) finishes.
#[tokio::test(start_paused = true)]
async fn the_configured_transfer_duration_cuts_a_fast_reader() {
    // 200 chunks of 64 KiB at one per second: 200 s.
    let size = 200 * 64 * 1024;
    let (a, toks) = app(size, configured("max_transfer_secs = 60", ""));
    let auth = toks.add();
    let (failed, aborted, got, secs) = read_fast(&a, &auth).await;
    assert!(failed && aborted, "not cut: {got} bytes in {secs} s");
    assert!(got < size / 2, "cut late: {got} bytes in {secs} s");
    assert!((59..=61).contains(&secs), "aborted at {secs} s, not 60");

    let (b, toks) = app(size, configured("", ""));
    let auth = toks.add();
    let (failed, aborted, got, _) = read_fast(&b, &auth).await;
    assert!(
        !failed && !aborted,
        "the default cut a 200 s download at {got}"
    );
    assert_eq!(got, size);
}

/// `api.max_downloads = 2` and `max_downloads_per_principal = 1` from the config: the second
/// download of one principal is `429`, the third download overall is `503`.
#[tokio::test(start_paused = true)]
async fn the_configured_download_caps_reach_the_route() {
    let live = configured("max_downloads = 2\nmax_downloads_per_principal = 1", "");
    let (a, toks) = app(1024 * 1024, live);
    let (p, q, r) = (toks.add(), toks.add(), toks.add());
    let first = get(&a, &p, FILE, None).await;
    assert_eq!(first.status(), StatusCode::OK);
    let again = get(&a, &p, FILE, None).await;
    assert_eq!(again.status(), StatusCode::TOO_MANY_REQUESTS);
    let second = get(&a, &q, FILE, None).await;
    assert_eq!(second.status(), StatusCode::OK);
    let third = get(&a, &r, FILE, None).await;
    assert_eq!(third.status(), StatusCode::SERVICE_UNAVAILABLE);
    drop((first, second));
    // Let the pumps see the dropped bodies and release their slots.
    for _ in 0..50 {
        tokio::task::spawn_blocking(|| ()).await.unwrap();
        tokio::task::yield_now().await;
    }
    tokio::time::advance(Duration::from_secs(6)).await;
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    let after = get(&a, &r, FILE, None).await;
    assert_eq!(after.status(), StatusCode::OK, "a freed slot is free again");
}

/// `live.max_media_streams_per_connection = n` from the config: `n` downloads fill one
/// connection, then both the download and the live route refuse it, for every legal `n`.
#[tokio::test(start_paused = true)]
async fn the_configured_budget_is_one_budget_for_downloads_and_live() {
    for n in 3..=12_u32 {
        let live = configured(
            "max_downloads = 32\nmax_downloads_per_principal = 16",
            &format!("[live]\nmax_media_streams_per_connection = {n}"),
        );
        let (a, toks) = app(1024 * 1024, live);
        let auth = toks.add();
        let (control, _end) = connection_control(Duration::from_secs(120));
        let mut held = Vec::new();
        for i in 0..n {
            let resp = get(&a, &auth, FILE, Some(&control)).await;
            assert_eq!(resp.status(), StatusCode::OK, "n={n} download {i}");
            held.push(resp);
        }
        let over = get(&a, &auth, FILE, Some(&control)).await;
        assert_eq!(over.status(), StatusCode::SERVICE_UNAVAILABLE, "n={n}");
        let live_resp = get(&a, &auth, LIVE, Some(&control)).await;
        assert_eq!(live_resp.status(), StatusCode::SERVICE_UNAVAILABLE, "n={n}");
        // Another connection is not touched by this one's budget.
        let (other, _end2) = connection_control(Duration::from_secs(120));
        let fresh = get(&a, &auth, FILE, Some(&other)).await;
        assert_eq!(fresh.status(), StatusCode::OK, "n={n} other connection");
        drop(held);
    }
}
