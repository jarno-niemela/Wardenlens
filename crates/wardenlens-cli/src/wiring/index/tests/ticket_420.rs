//! #420: the split handles, the downloads' lookup, the write variant, the scoped busy timeout on
//! reads and the pre-authentication reserve. Real time is only a hang guard; the lock deadline
//! runs on the fake clock and the permit wait on paused tokio time.

use wardenlens_core::config::Config;
use wardenlens_core::recording::{RelPath, SegmentRecord};
use wardenlens_core::storage::{SegmentIndex, Tier};
use wardenlens_index::BUSY_TIMEOUT;
use wardenlens_storage::{LookupError, SegmentLookup, StatvfsUsage};

use super::*;
use crate::wiring::{Tuning, prepare};

const HALF_SECOND: Duration = Duration::from_millis(500);

/// A fixture whose sleeper moves the fake clock by what it sleeps, and keeps the steps.
fn stepped() -> (Fixture, Arc<StepSleeper>) {
    let mut kept = None;
    let fx = Fixture::new(|clock| {
        let s = Arc::new(StepSleeper::new(clock));
        kept = Some(Arc::clone(&s));
        s
    });
    (fx, kept.unwrap())
}

fn total(steps: &[Duration]) -> Duration {
    steps.iter().sum()
}

// ---- the types: the request handle is not a SegmentIndex ----

trait AmbiguousIfSegmentIndex<A> {
    fn probe() {}
}
impl<T: ?Sized> AmbiguousIfSegmentIndex<()> for T {}
impl<T: ?Sized + SegmentIndex> AmbiguousIfSegmentIndex<u8> for T {}

fn implements_segment_index<T: SegmentIndex>() {}

/// Compile-time: if `SharedIndex` ever implemented `SegmentIndex`, naming `probe` for it would be
/// ambiguous and this file would not build. `BackgroundIndex` is the one implementor.
#[test]
fn the_request_handle_is_not_a_segment_index_and_the_background_handle_is() {
    let _ = <SharedIndex as AmbiguousIfSegmentIndex<_>>::probe;
    implements_segment_index::<BackgroundIndex>();
}

// ---- pre-authentication reserve (ADR 0009 form B note, decided in #420) ----

#[test]
fn the_reserve_is_at_least_four_of_the_sixteen() {
    assert_eq!(cell::LOOKUP_PERMITS, ADR_PERMITS);
    assert_eq!(cell::AUTH_RESERVE, ADR_AUTH_RESERVE);
    assert_eq!(cell::PREAUTH_PERMITS, ADR_PREAUTH_PERMITS);
}

/// A flood of unauthenticated lookups against a wedged index holds 12 permits and no more; an
/// authenticated read still gets a closure at once (the other 4).
#[tokio::test]
async fn a_pre_auth_flood_cannot_take_the_reserved_permits() {
    let fx = Fixture::new(spin);
    let held = fx.background.lock_background();
    let mut finds = Vec::new();
    for _ in 0..40 {
        let index = fx.index.clone();
        let id = *fx.token.id();
        finds.push(tokio::spawn(
            async move { TokenStore::find(&index, &id).await },
        ));
    }
    until("12 lookups wait for the lock", || {
        fx.outstanding() == ADR_PREAUTH_PERMITS
    })
    .await;
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert_eq!(fx.outstanding(), ADR_PREAUTH_PERMITS);
    assert_eq!(fx.peak(), ADR_PREAUTH_PERMITS);
    assert_eq!(fx.free_permits(), ADR_AUTH_RESERVE, "4 permits stay free");
    let index = fx.index.clone();
    let listing = tokio::spawn(async move { list_once(&index).await });
    until("the authenticated read gets a closure", || {
        fx.outstanding() == ADR_PREAUTH_PERMITS + 1
    })
    .await;
    drop(held);
    let page = tokio::time::timeout(HANG, listing).await.unwrap().unwrap();
    assert!(page.is_ok(), "{page:?}");
    for f in finds {
        let _ = tokio::time::timeout(HANG, f).await.unwrap();
    }
    until("everything ends", || fx.outstanding() == 0).await;
    assert_eq!(fx.free_permits(), ADR_PERMITS);
    assert!(fx.peak() <= ADR_PREAUTH_PERMITS + 1);
}

/// Lookups that give up waiting (cancelled, or at the deadline) return their pre-auth permit as
/// well as the main one.
#[tokio::test(start_paused = true)]
async fn a_pre_auth_wait_that_ends_returns_both_permits() {
    let fx = Fixture::new(spin);
    // All 16 main permits are taken: a lookup holds its pre-auth permit while it waits for one.
    let main: Vec<_> = (0..ADR_PERMITS)
        .map(|_| fx.index.cell.permits().try_acquire_owned().unwrap())
        .collect();
    let r = TokenStore::find(&fx.index, fx.token.id()).await;
    assert_eq!(r.err(), Some(TokenStoreError::Unavailable));
    assert_eq!(
        fx.index.cell.preauth_permits().available_permits(),
        ADR_PREAUTH_PERMITS
    );
    // And a thousand cancelled ones.
    let mut waiting = Vec::new();
    for _ in 0..1000 {
        let (index, id) = (fx.index.clone(), *fx.token.id());
        waiting.push(tokio::spawn(
            async move { TokenStore::find(&index, &id).await },
        ));
    }
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    for w in &waiting {
        w.abort();
    }
    for w in waiting {
        let _ = w.await;
    }
    drop(main);
    assert_eq!(
        fx.index.cell.preauth_permits().available_permits(),
        ADR_PREAUTH_PERMITS
    );
    assert_eq!(fx.free_permits(), ADR_PERMITS);
    assert_eq!(fx.peak(), 0);
}

// ---- the write variant (ADR 0009 section 7) ----

fn second_token() -> NewToken {
    let t = Token::generate().unwrap();
    NewToken {
        id: *t.id(),
        digest: t.secret().digest(),
        name: TokenName::new("written").unwrap(),
        created_at: UnixMs::new(1_700_000_000_001).unwrap(),
        role: wardenlens_core::user::Role::Viewer,
    }
}

#[tokio::test]
async fn a_write_runs_under_the_half_second_busy_timeout_and_restores_it() {
    let fx = Fixture::new(spin);
    let new = second_token();
    let id = new.id;
    let inside = fx
        .index
        .write(move |i| {
            i.insert_token(&new).unwrap();
            i.busy_timeout().unwrap()
        })
        .await
        .unwrap();
    assert_eq!(inside, HALF_SECOND);
    assert_eq!(
        fx.background.lock_background().busy_timeout().unwrap(),
        BUSY_TIMEOUT,
        "restored before the lock was released"
    );
    let found = TokenStore::find(&fx.index, &id).await;
    assert!(
        matches!(found, Ok(Some(_))),
        "the write reached the index: {found:?}"
    );
    assert_eq!(fx.outstanding(), 0);
    assert_eq!(fx.free_permits(), ADR_PERMITS);
}

#[tokio::test]
async fn a_panicking_write_restores_the_busy_timeout_and_the_next_write_works() {
    let fx = Fixture::new(spin);
    let r = fx
        .index
        .write(|i| -> () {
            let _ = i;
            panic!("the write panics under the short busy timeout")
        })
        .await;
    assert_eq!(r.err(), Some(RequestError::Failed));
    until("the permits return", || fx.free_permits() == ADR_PERMITS).await;
    assert_eq!(
        fx.background.lock_background().busy_timeout().unwrap(),
        BUSY_TIMEOUT
    );
    let again = fx.index.write(|i| i.busy_timeout().unwrap()).await;
    assert_eq!(again.unwrap(), HALF_SECOND);
}

/// The lock wait of a write ends at 2 s (the 2.5 s deadline less the 0.5 s busy timeout), on the
/// exact sleep sequence of the timed lock; the read's ends at 2 s as well.
#[tokio::test]
async fn a_write_gives_up_on_the_lock_at_two_seconds_on_the_exact_sleep_sequence() {
    let (fx, sleeper) = stepped();
    let held = fx.background.lock_background();
    let r = fx.index.write(|_| ()).await;
    assert_eq!(r.err(), Some(RequestError::Unavailable));
    let steps = sleeper.steps();
    assert_eq!(total(&steps), Duration::from_secs(2));
    assert_eq!(fx.clock.now(), Duration::from_secs(2));
    assert_eq!(steps[..5], [1, 2, 4, 8, 10].map(Duration::from_millis));
    drop(held);
    assert_eq!(fx.outstanding(), 0);
    assert_eq!(fx.free_permits(), ADR_PERMITS);
}

/// One millisecond before the write's lock deadline it still waits; at it, `Unavailable`.
#[tokio::test]
async fn a_write_waits_until_the_lock_deadline_and_not_before() {
    let fx = Fixture::new(spin);
    let held = fx.background.lock_background();
    let index = fx.index.clone();
    let request = tokio::spawn(async move { index.write(|_| ()).await });
    until("the closure waits", || fx.outstanding() == 1).await;
    fx.clock.advance(Duration::from_millis(1999));
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        fx.outstanding(),
        1,
        "1 ms before the deadline it still waits"
    );
    fx.clock.advance(MS);
    let r = tokio::time::timeout(HANG, request).await.unwrap().unwrap();
    assert_eq!(r.err(), Some(RequestError::Unavailable));
    drop(held);
}

/// A write waits for a permit up to its 2 s lock deadline, not 2.5 s: a permit that comes later
/// would be refused anyway (paused tokio time).
#[tokio::test(start_paused = true)]
async fn a_write_waits_for_a_permit_for_two_seconds_not_two_and_a_half() {
    let fx = Fixture::new(spin);
    let _permits: Vec<_> = (0..ADR_PERMITS)
        .map(|_| fx.index.cell.permits().try_acquire_owned().unwrap())
        .collect();
    let index = fx.index.clone();
    let write = tokio::spawn(async move { index.write(|_| ()).await });
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_millis(1999)).await;
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert!(!write.is_finished(), "1 ms before 2 s it still waits");
    tokio::time::advance(MS).await;
    // Checked before awaiting: paused time auto-advances inside `write.await` and would hide a
    // permit wait that is longer than 2 s.
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert!(write.is_finished(), "at 2 s it has given up");
    let r = write.await.unwrap();
    assert_eq!(r.err(), Some(RequestError::Unavailable));
    assert_eq!(fx.peak(), 0, "no closure started without a permit");
}

/// Writes share the 16 with the reads: 100 writes against a held lock leave 16 closures.
#[tokio::test]
async fn writes_take_the_same_sixteen_permits() {
    let fx = Fixture::new(spin);
    let held = fx.background.lock_background();
    let mut tasks = Vec::new();
    for _ in 0..100 {
        let index = fx.index.clone();
        tasks.push(tokio::spawn(async move { index.write(|_| ()).await }));
    }
    until("16 writers wait", || fx.outstanding() == ADR_PERMITS).await;
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert_eq!(fx.peak(), ADR_PERMITS);
    drop(held);
    for t in tasks {
        let _ = tokio::time::timeout(HANG, t).await.unwrap();
    }
    until("the closures end", || fx.outstanding() == 0).await;
    assert_eq!(fx.free_permits(), ADR_PERMITS);
}

// ---- a read waiting on busy_timeout after taking the lock (decided in #420) ----

/// Decision: a read, like a write, runs under the scoped 0.5 s busy timeout, so once it holds the
/// lock a statement cannot keep every other caller out for SQLite's 5 s. The default comes back
/// before the lock is released.
#[tokio::test]
async fn a_read_runs_under_the_half_second_busy_timeout_and_restores_it() {
    let fx = Fixture::new(spin);
    let inside = fx.index.read(|i| i.busy_timeout().unwrap()).await.unwrap();
    assert_eq!(inside, HALF_SECOND);
    let inside = fx
        .index
        .read_preauth(|i| i.busy_timeout().unwrap())
        .await
        .unwrap();
    assert_eq!(inside, HALF_SECOND);
    assert_eq!(
        fx.background.lock_background().busy_timeout().unwrap(),
        BUSY_TIMEOUT
    );
}

// ---- the downloads' segment lookup ----

/// `SegmentLookup::get` on a blocking thread, as `StorageFiles::open_segment` calls it.
async fn blocking_get(
    index: &SharedIndex,
    id: SegmentId,
) -> Result<Option<IndexedSegment>, LookupError> {
    let index = index.clone();
    tokio::time::timeout(
        HANG,
        tokio::task::spawn_blocking(move || SegmentLookup::get(&index, id)),
    )
    .await
    .expect("hang guard: the lookup did not answer")
    .unwrap()
}

#[tokio::test]
async fn a_healthy_lookup_answers_and_returns_everything() {
    let fx = Fixture::new(spin);
    assert_eq!(blocking_get(&fx.index, SegmentId::new(1)).await, Ok(None));
    assert_eq!(fx.peak(), 1, "the lookup counts against the closures");
    assert_eq!(fx.outstanding(), 0);
    assert_eq!(fx.free_permits(), ADR_PERMITS);
}

#[tokio::test]
async fn a_lookup_behind_a_held_lock_answers_unavailable_at_the_lock_deadline_on_the_fake_clock() {
    let (fx, sleeper) = stepped();
    let held = fx.background.lock_background();
    let r = blocking_get(&fx.index, SegmentId::new(1)).await;
    assert_eq!(r, Err(LookupError::Unavailable));
    assert_eq!(total(&sleeper.steps()), Duration::from_secs(2));
    assert_eq!(fx.clock.now(), Duration::from_secs(2));
    drop(held);
    assert_eq!(fx.outstanding(), 0);
    assert_eq!(fx.free_permits(), ADR_PERMITS);
}

#[tokio::test]
async fn a_lookup_waits_until_the_deadline_and_not_before() {
    let fx = Fixture::new(spin);
    let held = fx.background.lock_background();
    let index = fx.index.clone();
    let lookup = tokio::spawn(async move { blocking_get(&index, SegmentId::new(1)).await });
    until("the lookup waits", || fx.outstanding() == 1).await;
    fx.clock.advance(Duration::from_millis(1999));
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        fx.outstanding(),
        1,
        "1 ms before the deadline it still waits"
    );
    fx.clock.advance(MS);
    let r = tokio::time::timeout(HANG, lookup).await.unwrap().unwrap();
    assert_eq!(r, Err(LookupError::Unavailable));
    drop(held);
}

/// With the 16 permits taken, a lookup waits for one up to the same deadline and then gives up
/// without starting a closure.
#[tokio::test]
async fn a_lookup_without_a_permit_answers_unavailable_at_the_deadline() {
    let (fx, sleeper) = stepped();
    let permits: Vec<_> = (0..ADR_PERMITS)
        .map(|_| fx.index.cell.permits().try_acquire_owned().unwrap())
        .collect();
    let r = blocking_get(&fx.index, SegmentId::new(1)).await;
    assert_eq!(r, Err(LookupError::Unavailable));
    assert_eq!(total(&sleeper.steps()), Duration::from_secs(2));
    assert_eq!(fx.peak(), 0);
    // A permit freed in time is taken: the next lookup is served.
    drop(permits);
    assert_eq!(blocking_get(&fx.index, SegmentId::new(1)).await, Ok(None));
}

/// What a download's lookup costs the reserve: it is an authenticated caller and may take any
/// of the 16, including the 4 that a pre-auth flood cannot.
#[tokio::test]
async fn a_lookup_can_use_the_reserved_permits() {
    let fx = Fixture::new(spin);
    let _pre: Vec<_> = (0..ADR_PREAUTH_PERMITS)
        .map(|_| {
            let p = fx.index.cell.preauth_permits().try_acquire_owned().unwrap();
            let m = fx.index.cell.permits().try_acquire_owned().unwrap();
            (p, m)
        })
        .collect();
    assert_eq!(fx.free_permits(), ADR_AUTH_RESERVE);
    assert_eq!(blocking_get(&fx.index, SegmentId::new(1)).await, Ok(None));
}

// ---- the whole route: StorageFiles as the service builds it ----

struct Download {
    fx: Fixture,
    sleeper: Arc<StepSleeper>,
    served: Served,
    secret: String,
    id: SegmentId,
    body: Vec<u8>,
    _site: tempfile::TempDir,
}

/// The service's own `prepare`, so the test fails if the wiring does not hand the files the
/// request-path lookup; one hot segment with a file, a router whose token store never touches
/// the index.
async fn download() -> Download {
    let (fx, sleeper) = stepped();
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
    // A row and its file.
    let cam = camera();
    let started = UnixMs::new(1_700_000_000_000).unwrap();
    let body = b"0123456789".to_vec();
    let rel = RelPath::new(&cam, started).to_string();
    let file = site.path().join("hot").join(&rel);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, &body).unwrap();
    let id = fx
        .background
        .clone()
        .insert(&SegmentRecord::new(cam, started, 1000, 10, 30), Tier::Hot)
        .unwrap();
    let tuning = Tuning {
        allow_same_filesystem: true,
        ..Tuning::default()
    };
    let prepared = prepare(&config, &fx.background, &fx.index, StatvfsUsage, &tuning)
        .await
        .unwrap_or_else(|e| panic!("prepare: {e}"));
    let record = fx
        .index
        .read({
            let id = *fx.token.id();
            move |i| i.find_token(&id)
        })
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let router = wardenlens_api::router(
        Arc::new(FixedStore(*fx.token.id(), record)),
        Directory::new(Vec::new()),
        Links::default(),
        NoStorage,
        fx.index.clone(),
        prepared.files,
    );
    let served = serve(router).await;
    let secret = fx.token.expose();
    Download {
        fx,
        sleeper,
        served,
        secret,
        id,
        body,
        _site: site,
    }
}

#[tokio::test]
async fn a_download_row_lookup_answers_503_with_retry_after_at_the_deadline() {
    let d = download().await;
    let path = format!("/api/v1/recordings/{}/file", d.id.as_u64());
    // Healthy: the row comes through the request handle and the file is served.
    let (status, text) = d.served.get(&path, &d.secret).await;
    assert_eq!(status, 200, "{text}");
    assert!(text.ends_with("0123456789"), "{text}");
    assert_eq!(d.fx.peak(), 1, "the row lookup took a permit and the lock");
    // Unknown id: 404 through the same path.
    let (status, _) = d.served.get("/api/v1/recordings/999/file", &d.secret).await;
    assert_eq!(status, 404);
    // Wedged: 503 with `Retry-After`, after exactly 2 s of fake time, not a hang.
    let before = d.sleeper.steps().len();
    let held = d.fx.background.lock_background();
    let (status, response) = d.served.get(&path, &d.secret).await;
    assert_eq!(status, 503, "{response}");
    assert!(response.contains("retry-after: 5"), "{response}");
    assert!(
        response.contains(r#"{"error":"unavailable"}"#),
        "{response}"
    );
    assert_eq!(total(&d.sleeper.steps()[before..]), Duration::from_secs(2));
    drop(held);
    // The lock is free again: served.
    let (status, _) = d.served.get(&path, &d.secret).await;
    assert_eq!(status, 200);
    assert_eq!(d.body.len(), 10);
    d.served.stop().await;
    assert_eq!(d.fx.outstanding(), 0);
    assert_eq!(d.fx.free_permits(), ADR_PERMITS);
}

// ---- the scan itself (#420): raw strings, the file skip ----

/// Raw strings of every shape hide nothing: the code after them is scanned, and what is inside
/// them (a quote, a backslash, a banned word) is not code.
#[test]
fn code_only_reads_every_shape_of_raw_string() {
    for (src, want) in [
        ("r\"\\\"; lock_background()", "\"\";lock_background()"),
        ("r#\"a \" b\"#; x()", "\"\";x()"),
        ("r##\"a \"# b\"##; x()", "\"\";x()"),
        ("br\"\\\"; x()", "b\"\";x()"),
        ("cr\"\\\"; lock_background()", "c\"\";lock_background()"),
        ("cr#\"a\"#; x()", "c\"\";x()"),
        // `abr"x"` is the identifier `abr` and a string, not a raw string.
        ("abr\"x\"; y()", "abr\"\";y()"),
        ("acr\"x\"; y()", "acr\"\";y()"),
        ("r\"lock_background()\"; x()", "\"\";x()"),
        // Not raw strings: a raw identifier, and identifiers that end in `r`.
        ("r#try(); x()", "r#try();x()"),
        ("for \"a\"; x()", "for\"\";x()"),
        ("bar#x", "bar#x"),
    ] {
        assert_eq!(code_only(src), want, "{src}");
    }
}

/// Only `tests.rs` and `tests/` are skipped by name; `tests_x.rs` and `x_tests.rs` are scanned.
#[test]
fn the_scan_skips_only_tests_rs_and_tests_directories() {
    let dir = tempfile::tempdir().unwrap();
    for (rel, text) in [
        ("a.rs", "a"),
        ("tests.rs", "skipped"),
        ("tests_x.rs", "scanned"),
        ("x_tests.rs", "scanned"),
        ("sub/tests.rs", "skipped"),
        ("sub/b.rs", "b"),
        ("tests/c.rs", "skipped"),
        ("sub/tests/d.rs", "skipped"),
        ("not_rust.txt", "skipped"),
    ] {
        let p = dir.path().join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }
    let mut found = Vec::new();
    wiring_sources(dir.path(), &mut found);
    let mut names: Vec<_> = found
        .iter()
        .map(|(p, _)| {
            Path::new(p)
                .strip_prefix(dir.path())
                .unwrap()
                .display()
                .to_string()
        })
        .collect();
    names.sort();
    assert_eq!(names, ["a.rs", "sub/b.rs", "tests_x.rs", "x_tests.rs"]);
}

/// The rules the types do not cover: another file may not name the background handle or the
/// bare lock, and `include!` is banned everywhere.
#[test]
fn another_wiring_file_naming_the_background_handle_or_including_a_file_is_rejected() {
    let scan = |path: &str, text: &str| {
        let (path, text) = (path.to_owned(), text.to_owned());
        std::panic::catch_unwind(move || check_other_source(&path, &code_only(&text))).is_err()
    };
    assert!(!scan("wiring/http.rs", "fn f() {}"));
    assert!(scan("wiring/http.rs", "fn f(i: BackgroundIndex) {}"));
    assert!(scan("wiring/http.rs", "include!(\"x.rs\");"));
    assert!(scan("wiring/http.rs", "include! {\"x.rs\"}"));
    assert!(!scan("wiring/mod.rs", "fn f(i: BackgroundIndex) {}"));
    assert!(scan(
        "wiring/mod.rs",
        "fn f() { Storage::open(cfg, i, u); }"
    ));
    assert!(scan(
        "wiring/mod.rs",
        "fn f() { Storage::open_with(cfg, i, u, w); }"
    ));
    assert!(!scan(
        "wiring/mod.rs",
        "fn f() { Storage::open_on(h, cfg, i, u, l); }"
    ));
    // An alias of `Storage` hides the call but not the type of its result.
    assert!(scan(
        "wiring/mod.rs",
        "fn f(x: wardenlens_storage::StorageFiles<I>) {}"
    ));
    assert!(scan("wiring/http.rs", "type F = StorageFiles<I>;"));
    assert!(!scan("wiring/mod.rs", "fn f(x: RequestFiles) {}"));
}

// ---- a permit that arrives after the lock deadline (ADR 0009 section 7 rule 1) ----

/// A write waits for a permit up to 2.5 s but its lock deadline is 2 s: a permit that arrives at
/// or after 2 s (both clocks) with the lock free answers `Unavailable` and the work never runs;
/// one that arrives at 1.999 s is served. `work` runs are counted.
#[tokio::test(start_paused = true)]
async fn a_write_whose_permit_arrives_at_or_after_its_lock_deadline_does_not_run() {
    for (at_ms, served) in [(1999_u64, true), (2000, false), (2400, false)] {
        let fx = Fixture::new(spin);
        let mut permits: Vec<_> = (0..ADR_PERMITS)
            .map(|_| fx.index.cell.permits().try_acquire_owned().unwrap())
            .collect();
        let runs = Arc::new(AtomicUsize::new(0));
        let (index, count) = (fx.index.clone(), Arc::clone(&runs));
        let write = tokio::spawn(async move {
            index
                .write(move |_| {
                    count.fetch_add(1, Ordering::SeqCst);
                })
                .await
        });
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        let waited = Duration::from_millis(at_ms);
        tokio::time::advance(waited).await;
        fx.clock.advance(waited);
        drop(permits.pop());
        let r = write.await.unwrap();
        assert_eq!(r.is_ok(), served, "at {at_ms} ms: {r:?}");
        assert_eq!(runs.load(Ordering::SeqCst), usize::from(served), "{at_ms}");
        assert_eq!(fx.outstanding(), 0);
    }
}

/// The same for a read: its permit wait (tokio) can end in time while the lock deadline on the
/// injected clock has passed; the work then does not run. At 1.999 s it is served.
#[tokio::test(start_paused = true)]
async fn a_read_whose_permit_arrives_at_or_after_its_lock_deadline_does_not_run() {
    for (at_ms, served) in [(1999_u64, true), (2000, false), (2400, false)] {
        let fx = Fixture::new(spin);
        let mut permits: Vec<_> = (0..ADR_PERMITS)
            .map(|_| fx.index.cell.permits().try_acquire_owned().unwrap())
            .collect();
        let runs = Arc::new(AtomicUsize::new(0));
        let (index, count) = (fx.index.clone(), Arc::clone(&runs));
        let read = tokio::spawn(async move {
            index
                .read(move |_| {
                    count.fetch_add(1, Ordering::SeqCst);
                })
                .await
        });
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        // The permit wait itself is still inside its 2 s; only the injected clock has run on.
        tokio::time::advance(Duration::from_millis(at_ms.min(1999))).await;
        fx.clock.advance(Duration::from_millis(at_ms));
        drop(permits.pop());
        let r = read.await.unwrap();
        assert_eq!(r.is_ok(), served, "at {at_ms} ms: {r:?}");
        assert_eq!(runs.load(Ordering::SeqCst), usize::from(served), "{at_ms}");
        assert_eq!(fx.outstanding(), 0);
    }
}

/// A download's lookup gets its permit on the same poll that the clock reaches the deadline: the
/// permit poll succeeds before it looks at the clock, so the lock step must refuse.
#[tokio::test]
async fn a_lookup_whose_permit_arrives_at_or_after_the_deadline_is_unavailable() {
    for (at_ms, served) in [(1999_u64, true), (2000, false), (2400, false)] {
        let held: Arc<Mutex<Vec<tokio::sync::OwnedSemaphorePermit>>> = Arc::default();
        let release = Arc::clone(&held);
        let fx = Fixture::new(move |clock| {
            let clock = Arc::clone(clock);
            Arc::new(StepSleeper::with(&Arc::clone(&clock), move |_| {
                // On the first sleep: the clock jumps to `at_ms` and a permit comes free.
                if !release.lock().unwrap().is_empty() {
                    clock.set(Duration::from_millis(at_ms));
                    release.lock().unwrap().pop();
                }
            }))
        });
        {
            let mut h = held.lock().unwrap();
            for _ in 0..ADR_PERMITS {
                h.push(fx.index.cell.permits().try_acquire_owned().unwrap());
            }
        }
        let r = blocking_get(&fx.index, SegmentId::new(1)).await;
        let want = if served {
            Ok(None)
        } else {
            Err(LookupError::Unavailable)
        };
        assert_eq!(r, want, "at {at_ms} ms");
        assert_eq!(fx.outstanding(), 0);
        assert_eq!(fx.free_permits(), ADR_PERMITS - held.lock().unwrap().len());
    }
}

// ---- the clock is read after every sleep, before the next attempt ----

/// A sleeper that lands the fake clock at `land` whatever it was asked to sleep, and records
/// nothing else.
struct LandAt {
    clock: Arc<FakeClock>,
    land: Duration,
}

impl Sleeper for LandAt {
    fn sleep(&self, _: Duration) {
        self.clock.set(self.land);
    }
}

/// `wait_until`: the attempt after a sleep that ends at or past the deadline is not made (a
/// value that came free meanwhile is not taken); one that ends a tick before it is.
#[test]
fn wait_until_makes_no_attempt_after_a_sleep_that_ends_at_or_past_the_deadline() {
    let deadline = Duration::from_secs(2);
    for (land, taken) in [
        (Duration::from_millis(1999), true),
        (deadline, false),
        (Duration::from_millis(2400), false),
    ] {
        let clock = Arc::new(FakeClock::default());
        let sleeper = LandAt {
            clock: Arc::clone(&clock),
            land,
        };
        let calls = AtomicUsize::new(0);
        // Free from the second attempt on, i.e. "freed during the sleep".
        let r = cell::wait_until(deadline, clock.as_ref(), &sleeper, || {
            (calls.fetch_add(1, Ordering::SeqCst) >= 1).then_some(())
        });
        assert_eq!(r.is_ok(), taken, "landing at {land:?}");
        assert_eq!(calls.load(Ordering::SeqCst), if taken { 2 } else { 1 });
    }
}
