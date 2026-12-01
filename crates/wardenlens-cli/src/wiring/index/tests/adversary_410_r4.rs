//! Adversary round 4 (#410): the type-level cell and the shrunk scan.
//!
//! The scan tests feed variants of the real sources (each one compiles when applied) to the
//! checks and expect a rejection. The behaviour tests attack cancellation during the permit
//! wait and the cell's confinement at run time.

use super::*;

fn source(rel: &str) -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)).unwrap()
}

fn index_rejected(text: &str) -> bool {
    let text = text.to_owned();
    std::panic::catch_unwind(move || check_index_source("wiring/index.rs", &text)).is_err()
}

fn cell_rejected(text: &str) -> bool {
    let text = text.to_owned();
    std::panic::catch_unwind(move || check_cell_source("wiring/index/cell.rs", &text)).is_err()
}

fn other_rejected(path: &str, text: &str) -> bool {
    // The same rule the scan applies to every wiring file that is neither index.rs nor cell.rs.
    let (path, text) = (path.to_owned(), text.to_owned());
    std::panic::catch_unwind(move || {
        let code = code_only(&text);
        assert!(!code.contains("lock_background"));
        check_banned(&path, &code, false, false);
        assert!(!code.contains("Mutex<Index>"));
    })
    .is_err()
}

#[test]
fn the_current_sources_pass_the_checks() {
    assert!(!index_rejected(&source("src/wiring/index.rs")));
    assert!(!cell_rejected(&source("src/wiring/index/cell.rs")));
}

/// A raw string ending in a backslash (`r"\"`, valid Rust) is read by `code_only` as an escaped
/// quote, so the scan treats the following code as string contents until the next `"`. A
/// second bare-lock helper placed there is invisible to `check_index_source`; any wiring file can
/// then take the bare lock through it from `spawn_blocking` (plain `spawn_blocking` is allowed
/// outside index.rs).
#[test]
fn a_raw_string_ending_in_a_backslash_cannot_hide_a_bare_lock_helper() {
    let src = source("src/wiring/index.rs");
    let hidden = "const _SEP: &str = r\"\\\";
impl SharedIndex {
    pub(crate) fn guard(&self) -> std::sync::MutexGuard<'_, Index> {
        self.cell.lock_background()
    }
}
const _QUOTE: char = '\"';
";
    let evasive = format!("{src}\n{hidden}");
    assert!(
        index_rejected(&evasive),
        "a bare-lock helper behind r\"\\\" passes the scan"
    );
}

/// `include!` pulls a file into `cell`'s own scope, where the private `mutex` field is visible.
/// The included file is scanned only as an ordinary wiring file, where `.lock()` is not banned.
#[test]
fn an_include_in_cell_cannot_add_a_second_lock_site() {
    let cell = format!(
        "{}\ninclude!(\"guard.rs\");\n",
        source("src/wiring/index/cell.rs")
    );
    let included = "impl IndexCell {
    pub(super) fn guard(&self) -> MutexGuard<'_, Index> {
        self.mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
";
    assert!(
        cell_rejected(&cell) || other_rejected("wiring/index/guard.rs", included),
        "an included second lock site in cell passes both checks"
    );
}

/// A thousand requests that give up while waiting for a permit leave no waiter and take no
/// permit: the next request is served at once.
#[tokio::test(start_paused = true)]
async fn requests_cancelled_in_the_permit_wait_leak_nothing() {
    let fx = Fixture::new(spin);
    let permits: Vec<_> = (0..ADR_PERMITS)
        .map(|_| {
            Arc::clone(&fx.index.cell.permits())
                .try_acquire_owned()
                .unwrap()
        })
        .collect();
    let mut waiting = Vec::new();
    for _ in 0..1000 {
        let index = fx.index.clone();
        waiting.push(tokio::spawn(async move { list_once(&index).await }));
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
    assert_eq!(fx.peak(), 0, "no closure started without a permit");
    drop(permits);
    assert_eq!(fx.free_permits(), ADR_PERMITS);
    assert!(list_once(&fx.index).await.is_ok());
    assert_eq!(fx.free_permits(), ADR_PERMITS);
    assert_eq!(fx.outstanding(), 0);
}

/// A closure whose work panics while the index is held by a background caller: the permit
/// returns, the count falls, and the next lookup of the same token still authenticates only the
/// right secret (a panic never turns into an authenticated answer).
#[tokio::test]
async fn a_panic_in_the_work_returns_failed_and_releases_everything() {
    let fx = Fixture::new(spin);
    let r = fx
        .index
        .read(|_| -> () { panic!("the work panics inside the lock") })
        .await;
    assert_eq!(r.err(), Some(RequestError::Failed));
    until("the permits return", || fx.free_permits() == ADR_PERMITS).await;
    assert_eq!(fx.outstanding(), 0);
    assert!(fx.index.cell.is_poisoned(), "the panic poisoned the lock");
    let found = TokenStore::find(&fx.index, fx.token.id()).await;
    assert!(matches!(found, Ok(Some(_))), "{found:?}");
    let unknown = TokenStore::find(&fx.index, Token::generate().unwrap().id()).await;
    assert!(matches!(unknown, Ok(None)), "{unknown:?}");
}

/// The `SharedIndex` `Debug` output reveals nothing of the cell (SEC-6), and a clone shares the
/// same permits (a clone per request must not mint 16 fresh permits).
#[tokio::test]
async fn a_clone_shares_the_permits_and_debug_reveals_nothing() {
    let fx = Fixture::new(spin);
    let held = fx.index.lock_background();
    let clones: Vec<SharedIndex> = (0..40).map(|_| fx.index.clone()).collect();
    let mut tasks = Vec::new();
    for c in clones {
        tasks.push(tokio::spawn(async move { list_once(&c).await }));
    }
    until("16 closures wait", || fx.outstanding() == ADR_PERMITS).await;
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert_eq!(fx.outstanding(), ADR_PERMITS, "clones mint no permits");
    assert_eq!(format!("{:?}", fx.index), "SharedIndex { .. }");
    fx.clock.advance(Duration::from_secs(3));
    for t in tasks {
        let _ = tokio::time::timeout(HANG, t).await.unwrap();
    }
    drop(held);
    until("the closures end", || fx.outstanding() == 0).await;
}
