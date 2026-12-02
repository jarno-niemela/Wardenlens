//! Adversarial loader tests (#289 round 1): non-regular files in every position, sparse files
//! far over the caps, gzip-variant paths and boundary manifests. A thread plus `recv_timeout` is
//! only a generous hang guard.

use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::UnixListener;
use std::sync::mpsc;
use std::time::Duration;

use super::*;

/// The loader's code for `dir`, or a panic if it does not return within a generous bound.
fn code_guarded(dir: &Path) -> &'static str {
    let dir = dir.to_owned();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        tx.send(load(&dir).map_or_else(|e| e.code(), |_| "")).ok();
    });
    rx.recv_timeout(Duration::from_secs(60))
        .expect("the loader hung")
}

fn mkfifo(p: &Path) {
    let ok = std::process::Command::new("mkfifo")
        .arg(p)
        .status()
        .unwrap()
        .success();
    assert!(ok, "mkfifo");
}

/// A bundle whose index has a gzip variant `index.html.gz`.
fn gz_bundle(gz: &[u8]) -> TempDir {
    let dir = bundle();
    fs::write(dir.path().join("index.html.gz"), gz).unwrap();
    let mut e = entry("index.html", INDEX);
    e["gzip"] = json!({"size": gz.len(), "sha256": hex(gz)});
    fs::write(
        dir.path().join("manifest.json"),
        manifest(&[e, entry(&js_name(), JS)]),
    )
    .unwrap();
    dir
}

#[test]
fn a_fifo_in_any_position_is_refused_without_blocking() {
    // The manifest.
    let dir = bundle();
    fs::remove_file(dir.path().join("manifest.json")).unwrap();
    mkfifo(&dir.path().join("manifest.json"));
    assert_eq!(code_guarded(dir.path()), "manifest_unreadable");
    // An entry.
    let dir = bundle();
    fs::remove_file(dir.path().join(js_name())).unwrap();
    mkfifo(&dir.path().join(js_name()));
    assert_eq!(code_guarded(dir.path()), "file_unreadable");
    // A gzip variant.
    let dir = gz_bundle(b"gz");
    fs::remove_file(dir.path().join("index.html.gz")).unwrap();
    mkfifo(&dir.path().join("index.html.gz"));
    assert_eq!(code_guarded(dir.path()), "file_unreadable");
}

#[test]
fn a_unix_socket_entry_is_refused() {
    let dir = bundle();
    fs::remove_file(dir.path().join(js_name())).unwrap();
    let _sock = UnixListener::bind(dir.path().join(js_name())).unwrap();
    assert_eq!(code_guarded(dir.path()), "file_unreadable");
}

#[test]
fn the_gzip_variant_as_symlink_or_directory_is_refused() {
    let dir = gz_bundle(b"gz");
    let elsewhere = tempfile::tempdir().unwrap();
    fs::write(elsewhere.path().join("x"), b"gz").unwrap();
    fs::remove_file(dir.path().join("index.html.gz")).unwrap();
    symlink(elsewhere.path().join("x"), dir.path().join("index.html.gz")).unwrap();
    assert_eq!(code_guarded(dir.path()), "file_unreadable");

    let dir = gz_bundle(b"gz");
    fs::remove_file(dir.path().join("index.html.gz")).unwrap();
    fs::create_dir(dir.path().join("index.html.gz")).unwrap();
    assert_eq!(code_guarded(dir.path()), "file_unreadable");
}

#[test]
fn a_longer_gzip_variant_is_refused_by_size() {
    let dir = gz_bundle(b"gz");
    fs::write(dir.path().join("index.html.gz"), b"gzz").unwrap();
    assert_eq!(code_guarded(dir.path()), "file_size_mismatch");
}

#[test]
fn an_index_that_is_a_symlink_or_directory_is_refused() {
    let dir = bundle();
    let elsewhere = tempfile::tempdir().unwrap();
    fs::write(elsewhere.path().join("i"), INDEX).unwrap();
    fs::remove_file(dir.path().join("index.html")).unwrap();
    symlink(elsewhere.path().join("i"), dir.path().join("index.html")).unwrap();
    assert_eq!(code_guarded(dir.path()), "file_unreadable");

    let dir = bundle();
    fs::remove_file(dir.path().join("index.html")).unwrap();
    fs::create_dir(dir.path().join("index.html")).unwrap();
    assert_eq!(code_guarded(dir.path()), "file_unreadable");
}

#[test]
fn a_huge_sparse_manifest_is_refused_after_reading_at_most_the_cap() {
    let dir = bundle();
    let f = fs::File::create(dir.path().join("manifest.json")).unwrap();
    // 1 TiB, sparse: reading it whole would hang or exhaust memory.
    f.set_len(1 << 40).unwrap();
    drop(f);
    assert_eq!(code_guarded(dir.path()), "manifest_too_large");
}

#[test]
fn a_huge_sparse_entry_is_refused_after_reading_at_most_size_plus_one() {
    let dir = bundle();
    let f = fs::File::create(dir.path().join(js_name())).unwrap();
    f.set_len(1 << 40).unwrap();
    drop(f);
    assert_eq!(code_guarded(dir.path()), "file_size_mismatch");
    // The same for the gzip variant.
    let dir = gz_bundle(b"gz");
    let f = fs::File::create(dir.path().join("index.html.gz")).unwrap();
    f.set_len(1 << 40).unwrap();
    drop(f);
    assert_eq!(code_guarded(dir.path()), "file_size_mismatch");
}

#[test]
fn a_manifest_of_exactly_the_cap_that_is_valid_loads() {
    let dir = bundle();
    let mut m = manifest(&[entry("index.html", INDEX), entry(&js_name(), JS)]);
    m.resize(wardenlens_api::MAX_MANIFEST_BYTES, b' ');
    fs::write(dir.path().join("manifest.json"), &m).unwrap();
    assert_eq!(code_guarded(dir.path()), "");
    m.push(b' ');
    fs::write(dir.path().join("manifest.json"), &m).unwrap();
    assert_eq!(code_guarded(dir.path()), "manifest_too_large");
}

#[test]
fn an_empty_manifest_is_invalid() {
    let dir = bundle();
    fs::write(dir.path().join("manifest.json"), b"").unwrap();
    assert_eq!(code_guarded(dir.path()), "manifest_invalid");
}

#[test]
fn the_total_cap_counts_gzip_and_is_refused_from_the_manifest_alone() {
    // Four 8 MiB raw entries plus one gzip byte: over 32 MiB, every file on disk tiny.
    let dir = bundle();
    let mut files = vec![entry("index.html", INDEX)];
    for i in 0..4 {
        let data = format!("file {i}");
        let name = format!("f{i}-{}.js", &hex(data.as_bytes())[..16]);
        fs::write(dir.path().join(&name), data.as_bytes()).unwrap();
        let mut e = entry(&name, data.as_bytes());
        e["size"] = json!(8_388_608u64);
        if i == 3 {
            e["gzip"] = json!({"size": 1, "sha256": hex(b"x")});
        }
        files.push(e);
    }
    // index (small) + 4 x 8 MiB + 1 > 32 MiB.
    fs::write(dir.path().join("manifest.json"), manifest(&files)).unwrap();
    assert_eq!(code_guarded(dir.path()), "bundle_too_large");
}

#[test]
fn sixty_four_entries_load_and_sixty_five_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("index.html"), INDEX).unwrap();
    let mut files = vec![entry("index.html", INDEX)];
    for i in 0..64 {
        let data = format!("entry {i}");
        let name = format!("e{i}-{}.js", &hex(data.as_bytes())[..16]);
        fs::write(dir.path().join(&name), data.as_bytes()).unwrap();
        files.push(entry(&name, data.as_bytes()));
    }
    fs::write(dir.path().join("manifest.json"), manifest(&files[..64])).unwrap();
    let (_, summary) = load(dir.path()).unwrap();
    assert_eq!(summary.files, 64);
    fs::write(dir.path().join("manifest.json"), manifest(&files)).unwrap();
    assert_eq!(code_guarded(dir.path()), "too_many_files");
}

#[test]
fn an_unreadable_file_or_directory_is_refused() {
    // Controller-ruled edit: root ignores mode bits, so the permission cases cannot fail there.
    if rustix::process::getuid().is_root() {
        return;
    }
    let dir = bundle();
    let p = dir.path().join(js_name());
    fs::set_permissions(&p, fs::Permissions::from_mode(0o000)).unwrap();
    assert_eq!(code_guarded(dir.path()), "file_unreadable");
    fs::set_permissions(&p, fs::Permissions::from_mode(0o644)).unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o100)).unwrap();
    let got = code_guarded(dir.path());
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(got, "assets_dir_unreadable");
}

#[test]
fn a_symlinked_assets_dir_is_refused_whatever_the_spelling() {
    let real = bundle();
    let parent = tempfile::tempdir().unwrap();
    let link = parent.path().join("ui");
    symlink(real.path(), &link).unwrap();
    for spelling in [
        link.display().to_string(),
        format!("{}/", link.display()),
        format!("{}//", link.display()),
    ] {
        assert_eq!(
            code_guarded(Path::new(&spelling)),
            "assets_dir_unreadable",
            "{spelling}"
        );
    }
}

#[test]
fn a_symlink_to_the_manifest_name_listed_as_entry_cannot_smuggle_files() {
    // Names that would reach other files through the gzip suffix or odd spellings.
    for name in [
        "manifest.json",
        "index.html.gz",
        "app-0123456789abcdef.js.gz",
        "./index.html",
        "index.html/",
        "INDEX.html",
        "app-0123456789ABCDEF.js",
        "app-0123456789abcdef.js\u{0}",
        "app-0123456789abcdef.j\u{200b}s",
        "",
    ] {
        let dir = bundle();
        fs::write(
            dir.path().join("manifest.json"),
            manifest(&[entry("index.html", INDEX), entry(name, JS)]),
        )
        .unwrap();
        let got = code_guarded(dir.path());
        assert!(
            ["bad_file_name", "bad_file_extension"].contains(&got),
            "{name:?}: {got}"
        );
    }
}

type Mutate = Box<dyn Fn(&Path)>;

#[test]
fn every_refusal_logs_one_error_line_without_path_or_name() {
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);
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

    let secret = "zzsecret-0123456789abcdef.js";
    let cases: Vec<Mutate> = vec![
        // Name-hash mismatch carrying the secret name.
        Box::new(move |p: &Path| {
            fs::write(
                p.join("manifest.json"),
                manifest(&[entry("index.html", INDEX), entry(secret, JS)]),
            )
            .unwrap();
        }),
        // Missing listed file.
        Box::new(|p: &Path| fs::remove_file(p.join(js_name())).unwrap()),
        // Invalid JSON quoting a path.
        Box::new(|p: &Path| {
            fs::write(p.join("manifest.json"), format!("{{\"{}\"", p.display())).unwrap();
        }),
        // Hash mismatch.
        Box::new(|p: &Path| {
            let mut c = JS.to_vec();
            c[0] ^= 1;
            fs::write(p.join(js_name()), c).unwrap();
        }),
    ];
    for (i, mutate) in cases.iter().enumerate() {
        let dir = bundle();
        mutate(dir.path());
        let capture = Capture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_ansi(false)
            .finish();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let loaded = tracing::subscriber::with_default(subscriber, || {
            runtime.block_on(load_for_serve(Some(dir.path()))).is_some()
        });
        let log = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
        assert!(!loaded, "case {i}");
        assert_eq!(log.lines().count(), 1, "case {i}: {log}");
        assert!(log.contains("ERROR"), "case {i}: {log}");
        for hidden in [
            dir.path().to_str().unwrap(),
            secret,
            "zzsecret",
            js_name().as_str(),
        ] {
            assert!(!log.contains(hidden), "case {i} names {hidden}: {log}");
        }
    }
}
