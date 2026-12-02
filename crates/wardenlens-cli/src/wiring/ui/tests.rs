//! The bundle loader (#289) on synthetic bundles in temporary directories. Nothing here reads
//! the user's configuration or a real bundle.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use serde_json::{Value, json};
use sha2::Digest as _;
use tempfile::TempDir;

use super::*;

/// A SHA-256 of `data` as lowercase hex.
fn hex(data: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for b in sha2::Sha256::digest(data) {
        write!(out, "{b:02x}").ok();
    }
    out
}

pub(in crate::wiring) const INDEX: &[u8] = b"<!doctype html><title>synthetic</title>";
pub(in crate::wiring) const JS: &[u8] = b"console.log('synthetic');";
const OPENAPI: &str = "0000000000000000000000000000000000000000000000000000000000000000";

pub(in crate::wiring) fn js_name() -> String {
    format!("app-{}.js", &hex(JS)[..16])
}

pub(in crate::wiring) fn manifest(files: &[Value]) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "schema": 1, "index": "index.html", "openapi_sha256": OPENAPI, "files": files
    }))
    .unwrap()
}

pub(in crate::wiring) fn entry(name: &str, data: &[u8]) -> Value {
    json!({"name": name, "size": data.len(), "sha256": hex(data)})
}

/// A bundle of `index.html` and one `.js`, in a fresh directory.
pub(in crate::wiring) fn bundle() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("index.html"), INDEX).unwrap();
    fs::write(dir.path().join(js_name()), JS).unwrap();
    fs::write(
        dir.path().join("manifest.json"),
        manifest(&[entry("index.html", INDEX), entry(&js_name(), JS)]),
    )
    .unwrap();
    dir
}

fn code(dir: &Path) -> &'static str {
    load(dir).map(|_| "").unwrap_err().code()
}

#[test]
fn a_valid_bundle_loads_and_counts_every_byte() {
    let dir = bundle();
    let (_, summary) = load(dir.path()).unwrap();
    assert_eq!(summary.files, 2);
    assert_eq!(
        summary.bytes,
        u64::try_from(INDEX.len() + JS.len()).unwrap()
    );
}

#[test]
fn a_gzip_variant_is_read_and_counted() {
    let dir = tempfile::tempdir().unwrap();
    // The loader reads `<name>.gz` as bytes and `UiAssets::new` checks size and digest; the
    // content is not interpreted at load (ADR 0010 section 4).
    let gz = b"not-really-gzip-but-listed";
    fs::write(dir.path().join("index.html"), INDEX).unwrap();
    fs::write(dir.path().join("index.html.gz"), gz).unwrap();
    let mut e = entry("index.html", INDEX);
    e["gzip"] = json!({"size": gz.len(), "sha256": hex(gz)});
    fs::write(dir.path().join("manifest.json"), manifest(&[e])).unwrap();
    let (_, summary) = load(dir.path()).unwrap();
    assert_eq!(
        summary.bytes,
        u64::try_from(INDEX.len() + gz.len()).unwrap()
    );
    fs::remove_file(dir.path().join("index.html.gz")).unwrap();
    assert_eq!(code(dir.path()), "file_unreadable");
}

#[test]
fn a_missing_or_unusable_directory_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(code(&dir.path().join("absent")), "assets_dir_unreadable");
    assert_eq!(code(dir.path()), "manifest_unreadable");
    // A file where the directory should be.
    let f = dir.path().join("file");
    fs::write(&f, b"x").unwrap();
    assert_eq!(code(&f), "assets_dir_unreadable");
}

#[test]
fn a_symlinked_assets_dir_is_refused() {
    let real = bundle();
    let parent = tempfile::tempdir().unwrap();
    let link = parent.path().join("ui");
    symlink(real.path(), &link).unwrap();
    assert_eq!(code(&link), "assets_dir_unreadable");
}

#[test]
fn a_symlinked_manifest_is_refused() {
    let dir = bundle();
    let other = tempfile::tempdir().unwrap();
    fs::rename(
        dir.path().join("manifest.json"),
        other.path().join("manifest.json"),
    )
    .unwrap();
    symlink(
        other.path().join("manifest.json"),
        dir.path().join("manifest.json"),
    )
    .unwrap();
    assert_eq!(code(dir.path()), "manifest_unreadable");
}

#[test]
fn a_symlinked_entry_is_refused_whatever_it_points_at() {
    // Inside the directory, outside it, and at a directory.
    for target in ["inside", "outside", "dir"] {
        let dir = bundle();
        let elsewhere = tempfile::tempdir().unwrap();
        let name = js_name();
        fs::remove_file(dir.path().join(&name)).unwrap();
        let to = match target {
            "inside" => {
                fs::write(dir.path().join("real.bin"), JS).unwrap();
                dir.path().join("real.bin")
            }
            "outside" => {
                fs::write(elsewhere.path().join("x"), JS).unwrap();
                elsewhere.path().join("x")
            }
            _ => elsewhere.path().to_owned(),
        };
        symlink(to, dir.path().join(&name)).unwrap();
        assert_eq!(code(dir.path()), "file_unreadable", "{target}");
    }
}

#[test]
fn a_dotdot_or_slash_entry_is_refused_before_any_file_is_opened() {
    for name in [
        "../app-0123456789abcdef.js",
        "sub/app-0123456789abcdef.js",
        "/etc/passwd",
        "..",
        "app-0123456789abcdef.js/..",
    ] {
        let dir = bundle();
        fs::write(
            dir.path().join("manifest.json"),
            manifest(&[entry("index.html", INDEX), entry(name, JS)]),
        )
        .unwrap();
        assert_eq!(code(dir.path()), "bad_file_name", "{name}");
    }
}

#[test]
fn a_file_that_is_not_regular_is_refused() {
    let dir = bundle();
    let name = js_name();
    fs::remove_file(dir.path().join(&name)).unwrap();
    fs::create_dir(dir.path().join(&name)).unwrap();
    assert_eq!(code(dir.path()), "file_unreadable");
}

#[test]
fn a_file_longer_or_shorter_than_its_entry_is_refused_with_the_size_code() {
    for data in [[JS, b"!"].concat(), JS[..JS.len() - 1].to_vec()] {
        let dir = bundle();
        fs::write(dir.path().join(js_name()), data).unwrap();
        assert_eq!(code(dir.path()), "file_size_mismatch");
    }
}

#[test]
fn a_changed_file_of_the_same_size_is_refused_by_its_digest() {
    let dir = bundle();
    let mut changed = JS.to_vec();
    changed[0] ^= 1;
    fs::write(dir.path().join(js_name()), changed).unwrap();
    assert_eq!(code(dir.path()), "file_hash_mismatch");
}

#[test]
fn caps_are_refused_from_the_manifest_alone() {
    // An entry claiming more than 8 MiB is refused without reading anything: the file on disk is
    // tiny, so reading it would give a different code.
    let dir = bundle();
    let name = js_name();
    let mut e = entry(&name, JS);
    e["size"] = json!(8_388_609u64);
    fs::write(
        dir.path().join("manifest.json"),
        manifest(&[entry("index.html", INDEX), e]),
    )
    .unwrap();
    assert_eq!(code(dir.path()), "file_too_large");
    // A manifest over 64 KiB.
    let big = vec![b' '; wardenlens_api::MAX_MANIFEST_BYTES + 1];
    fs::write(dir.path().join("manifest.json"), big).unwrap();
    assert_eq!(code(dir.path()), "manifest_too_large");
    // Exactly at the cap is read, then refused as invalid JSON, not as too large.
    let at = vec![b' '; wardenlens_api::MAX_MANIFEST_BYTES];
    fs::write(dir.path().join("manifest.json"), at).unwrap();
    assert_eq!(code(dir.path()), "manifest_invalid");
}

#[test]
fn a_manifest_with_garbage_or_a_wrong_schema_is_refused() {
    let dir = bundle();
    fs::write(dir.path().join("manifest.json"), b"\xff\xfe not json").unwrap();
    assert_eq!(code(dir.path()), "manifest_invalid");
    fs::write(
        dir.path().join("manifest.json"),
        serde_json::to_vec(&json!({"schema": 2, "index": "index.html",
            "openapi_sha256": OPENAPI, "files": []}))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(code(dir.path()), "manifest_schema");
}

#[test]
fn the_error_text_never_carries_a_path_or_a_name() {
    // The Display of every variant is fixed text; `Invalid` carries a code from a fixed table.
    let secret = "SECRET-NAME-0123456789abcdef.js";
    let dir = bundle();
    fs::write(
        dir.path().join("manifest.json"),
        manifest(&[entry("index.html", INDEX), entry(secret, JS)]),
    )
    .unwrap();
    let err = load(dir.path()).map(|_| ()).unwrap_err();
    let shown = format!("{err} {err:?} {}", err.code());
    assert!(!shown.contains("SECRET"), "{shown}");
    assert!(!shown.contains(dir.path().to_str().unwrap()), "{shown}");
}

/// A log writer shared by the tests that read what the loader logged.
#[derive(Clone, Default)]
pub(in crate::wiring) struct Capture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl Capture {
    /// Everything written so far.
    pub(in crate::wiring) fn text(&self) -> String {
        let bytes = self.0.lock().map_or_else(|_| Vec::new(), |v| v.clone());
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// A subscriber that writes here, without colours.
    pub(in crate::wiring) fn subscriber(&self) -> impl tracing::Subscriber + Send + Sync + 'static {
        tracing_subscriber::fmt()
            .with_writer(self.clone())
            .with_ansi(false)
            .finish()
    }
}

impl std::io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Ok(mut v) = self.0.lock() {
            v.extend_from_slice(buf);
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl tracing_subscriber::fmt::MakeWriter<'_> for Capture {
    type Writer = Self;
    fn make_writer(&self) -> Self {
        self.clone()
    }
}

mod adversary_289;

mod logging {
    use super::*;

    fn logged(dir: Option<&Path>) -> (bool, String) {
        let capture = Capture::default();
        let subscriber = capture.subscriber();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let loaded = tracing::subscriber::with_default(subscriber, || {
            runtime.block_on(load_for_serve(dir)).is_some()
        });
        (loaded, capture.text())
    }

    #[test]
    fn a_refused_bundle_logs_one_error_without_names_paths_or_bytes() {
        let secret = "SECRET-NAME-0123456789abcdef.js";
        let dir = bundle();
        fs::write(
            dir.path().join("manifest.json"),
            manifest(&[entry("index.html", INDEX), entry(secret, JS)]),
        )
        .unwrap();
        let (loaded, log) = logged(Some(dir.path()));
        assert!(!loaded);
        assert_eq!(log.lines().count(), 1, "{log}");
        assert!(
            log.contains("ERROR") && log.contains("bad_file_name"),
            "{log}"
        );
        assert!(!log.contains("SECRET"), "{log}");
        assert!(!log.contains(dir.path().to_str().unwrap()), "{log}");
        assert!(!log.contains("synthetic"), "{log}");
    }

    #[test]
    fn a_symlinked_entry_logs_one_error_without_the_target() {
        let dir = bundle();
        let elsewhere = tempfile::tempdir().unwrap();
        fs::write(elsewhere.path().join("x"), JS).unwrap();
        fs::remove_file(dir.path().join(js_name())).unwrap();
        symlink(elsewhere.path().join("x"), dir.path().join(js_name())).unwrap();
        let (loaded, log) = logged(Some(dir.path()));
        assert!(!loaded);
        assert_eq!(log.lines().count(), 1, "{log}");
        assert!(log.contains("file_unreadable"), "{log}");
        assert!(!log.contains(elsewhere.path().to_str().unwrap()), "{log}");
        assert!(!log.contains(&js_name()), "{log}");
    }

    #[test]
    fn a_loaded_bundle_logs_one_info_line_and_an_unset_dir_one_info_line() {
        let dir = bundle();
        let (loaded, log) = logged(Some(dir.path()));
        assert!(loaded);
        assert_eq!(log.lines().count(), 1, "{log}");
        assert!(log.contains("INFO") && log.contains("files=2"), "{log}");
        let (loaded, log) = logged(None);
        assert!(!loaded);
        assert_eq!(log.lines().count(), 1, "{log}");
        assert!(!log.contains("ERROR"), "{log}");
    }
}

/// A source that never ends and counts every byte it hands out.
struct Endless(std::sync::Arc<std::sync::atomic::AtomicU64>);

impl std::io::Read for Endless {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        buf.fill(b'x');
        self.0.fetch_add(
            u64::try_from(buf.len()).unwrap(),
            std::sync::atomic::Ordering::SeqCst,
        );
        Ok(buf.len())
    }
}

#[test]
fn read_capped_asks_for_at_most_one_byte_past_the_size() {
    for size in [0u64, 1, 10, 4096, 100_000] {
        let served = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let got = read_capped(Endless(served.clone()), size).unwrap();
        assert_eq!(
            u64::try_from(got.len()).unwrap(),
            size + 1,
            "one past the size, so the caller can refuse it"
        );
        assert_eq!(
            served.load(std::sync::atomic::Ordering::SeqCst),
            size + 1,
            "size {size}: nothing was requested past size + 1"
        );
    }
    // A shorter source is returned whole.
    assert_eq!(read_capped(&b"abc"[..], 10).unwrap(), b"abc");
}

#[test]
fn a_fifo_entry_is_refused_without_hanging() {
    let dir = bundle();
    let name = js_name();
    fs::remove_file(dir.path().join(&name)).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(dir.path().join(&name))
            .status()
            .unwrap()
            .success()
    );
    let path = dir.path().to_owned();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        tx.send(load(&path).map(|_| "").unwrap_err().code()).ok();
    });
    let got = rx
        .recv_timeout(std::time::Duration::from_secs(60))
        .expect("the loader hung on a FIFO");
    assert_eq!(got, "file_unreadable");
}

#[tokio::test]
async fn a_stop_signal_wins_over_a_load_that_never_finishes() {
    let stop = CancelToken::new();
    let canceller = stop.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        canceller.cancel();
    });
    let got = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        load_unless_stopped(&stop, std::future::pending()),
    )
    .await
    .expect("a stalled load delayed the stop signal");
    assert!(got.is_none());
}

#[tokio::test]
async fn a_load_that_finishes_before_any_stop_is_returned() {
    let dir = bundle();
    let stop = CancelToken::new();
    let got = load_unless_stopped(&stop, load_for_serve(Some(dir.path()))).await;
    assert!(
        got.is_some(),
        "the bundle must be served when nothing stops it"
    );
}
