//! The certificate loader (ADR 0009 section 8.3), the reload (section 8.6) and the fixtures the
//! listener tests share. Certificates are synthetic, generated here with rcgen and written to
//! temporary directories; nothing of the user's is read.

#![expect(
    clippy::arithmetic_side_effects,
    reason = "tests: small bounded synthetic values"
)]

use std::fs;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};
use std::path::Path;
use std::time::Duration;

use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};
use tokio::sync::mpsc;
use tokio::time::Instant;
use wardenlens_fsutil::FsError;
use wardenlens_tls::testing::TestClient;
use wardenlens_tls::{ServerTlsConfig, TlsPolicyError};

use super::*;
use crate::wiring::ui::tests::Capture;

/// A throwaway CA that signs leaves.
pub(crate) struct Pki {
    pub(crate) ca_pem: String,
    issuer: Issuer<'static, KeyPair>,
}

/// A leaf certificate and its key, as PEM.
pub(crate) struct Leaf {
    pub(crate) cert_pem: String,
    pub(crate) key_pem: String,
    key_der: Vec<u8>,
}

/// The name every test client verifies (an IP SAN: the listeners are on loopback).
pub(crate) const NAME: &str = "127.0.0.1";

impl Pki {
    pub(crate) fn new() -> Self {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params
            .distinguished_name
            .push(DnType::CommonName, "wardenlens test CA");
        let ca_pem = params.self_signed(&key).unwrap().pem();
        Self {
            ca_pem,
            issuer: Issuer::new(params, key),
        }
    }

    /// A fresh leaf (a new key) valid for [`NAME`].
    pub(crate) fn leaf(&self) -> Leaf {
        let key = KeyPair::generate().unwrap();
        let params =
            CertificateParams::new(vec![NAME.to_owned(), "nvr.example.test".to_owned()]).unwrap();
        let cert = params.signed_by(&key, &self.issuer).unwrap();
        Leaf {
            cert_pem: cert.pem(),
            key_pem: key.serialize_pem(),
            key_der: key.serialize_der(),
        }
    }

    /// A client that trusts this CA and expects [`NAME`]; `alpn` as it offers.
    pub(crate) fn client(&self, alpn: &[&[u8]]) -> TestClient {
        TestClient::hybrid_first(self.ca_pem.as_bytes(), NAME)
            .unwrap()
            .with_alpn(alpn)
    }
}

/// Writes `bytes` to `path` with exactly `mode`.
pub(crate) fn write_file(path: &Path, bytes: &[u8], mode: u32) {
    use std::io::Write;
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(path)
        .unwrap();
    f.write_all(bytes).unwrap();
    drop(f);
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// `cert.pem` (0644) and `key.pem` (0600) of `leaf` in `dir`.
pub(crate) fn write_pair(dir: &Path, leaf: &Leaf) -> TlsFiles {
    let files = TlsFiles::new(&dir.join("cert.pem"), &dir.join("key.pem"));
    write_file(&files.cert, leaf.cert_pem.as_bytes(), 0o644);
    write_file(&files.key, leaf.key_pem.as_bytes(), 0o600);
    files
}

/// Replaces `path` by a new file (a new inode), as a certificate renewal tool does.
fn replace(path: &Path, bytes: &[u8], mode: u32) {
    let tmp = path.with_extension("new");
    write_file(&tmp, bytes, mode);
    fs::rename(&tmp, path).unwrap();
}

/// The text of the whole chain of an error.
fn chain(e: &TlsFileError) -> String {
    crate::commands::error_chain(e)
}

/// The reload tests share the `warn` and `info` call sites of `Reloader::check`, and one of them
/// reads the log through a thread-local subscriber: a call site first hit by a test without one
/// can be cached as uninterested, so they run one at a time.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn dir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

#[test]
fn a_matching_pair_loads_and_the_certificate_may_be_world_readable() {
    let (pki, d) = (Pki::new(), dir());
    let files = write_pair(d.path(), &pki.leaf());
    assert_eq!(
        fs::metadata(&files.cert).unwrap().permissions().mode() & 0o777,
        0o644
    );
    for mode in [0o600, 0o400] {
        fs::set_permissions(&files.key, fs::Permissions::from_mode(mode)).unwrap();
        assert!(load(&files).is_ok(), "key mode {mode:o}");
    }
}

/// ADR 0009 section 8.3 as a table over the whole mode space of the key file: any group or other
/// bit, and a setuid, setgid or sticky bit, refuses it, and the error names the path and no
/// content.
#[test]
fn a_key_with_any_group_or_other_bit_is_refused_naming_its_path_and_no_content() {
    let (pki, d) = (Pki::new(), dir());
    let leaf = pki.leaf();
    let files = write_pair(d.path(), &leaf);
    let body: Vec<&str> = leaf.key_pem.lines().filter(|l| l.len() > 20).collect();
    let mut refused = 0;
    for mode in 0o000..=0o7777_u32 {
        let insecure = mode & 0o7077 != 0;
        // Only the modes that keep the owner able to read the file can be loaded at all.
        if mode & 0o400 == 0 && !insecure {
            continue;
        }
        fs::set_permissions(&files.key, fs::Permissions::from_mode(mode)).unwrap();
        match load(&files) {
            Ok(_) => assert!(!insecure, "mode {mode:o} was accepted"),
            Err(e) => {
                assert!(insecure, "mode {mode:o} was refused: {e:?}");
                refused += 1;
                let TlsFileError::Key { path, source } = &e else {
                    panic!("mode {mode:o}: {e:?}");
                };
                assert_eq!(path, &files.key);
                // Without the owner's read bit the open itself fails (`EACCES`, unless the tests run as root).
                if mode & 0o400 != 0 || rustix::process::geteuid().is_root() {
                    assert!(
                        matches!(source, FsError::InsecureMode { .. }),
                        "{mode:o}: {source:?}"
                    );
                }
                let text = format!("{} | {e:?}", chain(&e));
                assert!(text.contains(files.key.to_str().unwrap()), "{text}");
                for line in &body {
                    assert!(!text.contains(line), "the key content is in the error");
                }
            }
        }
    }
    assert!(
        refused > 3000,
        "the table covers the insecure modes ({refused})"
    );
}

#[test]
fn a_key_or_certificate_that_is_a_symlink_a_directory_or_missing_is_refused_naming_the_path() {
    let (pki, d) = (Pki::new(), dir());
    let files = write_pair(d.path(), &pki.leaf());
    let other = d.path().join("other");
    // Symlinks, to a real file: the final component is never followed.
    fs::rename(&files.key, &other).unwrap();
    symlink(&other, &files.key).unwrap();
    let e = load(&files).unwrap_err();
    // `open_existing_private_file` does not name the symlink case: the open fails with `ELOOP`.
    assert!(
        matches!(&e, TlsFileError::Key { source, path }
            if source.errno() == Some(rustix::io::Errno::LOOP) && path == &files.key),
        "{e:?}"
    );
    fs::remove_file(&files.key).unwrap();
    fs::rename(&other, &files.key).unwrap();
    fs::rename(&files.cert, &other).unwrap();
    symlink(&other, &files.cert).unwrap();
    let e = load(&files).unwrap_err();
    assert!(
        matches!(&e, TlsFileError::Cert { source: FsError::Symlink, path } if path == &files.cert),
        "{e:?}"
    );
    // Missing.
    fs::remove_file(&files.cert).unwrap();
    let e = load(&files).unwrap_err();
    assert!(
        matches!(&e, TlsFileError::Cert { source, path } if source.is_not_found() && path == &files.cert),
        "{e:?}"
    );
    fs::remove_file(&files.key).unwrap();
    write_file(&files.cert, b"x", 0o644);
    let e = load(&files).unwrap_err();
    assert!(
        matches!(&e, TlsFileError::Key { source, path } if source.is_not_found() && path == &files.key),
        "{e:?}"
    );
    // A directory.
    fs::create_dir(&files.key).unwrap();
    let e = load(&files).unwrap_err();
    assert!(
        matches!(
            &e,
            TlsFileError::Key {
                source: FsError::NotRegular,
                ..
            }
        ),
        "{e:?}"
    );
}

/// A certificate owned by another user is refused (the file is `/etc/passwd`: only opened, never
/// read; skipped when the tests run as root, which owns it).
#[test]
fn a_certificate_owned_by_another_user_is_refused() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    let path = Path::new("/etc/passwd");
    let e = open_cert(path).unwrap_err();
    assert!(
        matches!(&e, TlsFileError::CertOwner { path: p, found: 0, .. } if p == path),
        "{e:?}"
    );
}

/// The caps are exact: at the cap the file is read (and refused as an identity, here), one byte
/// over it is refused as too large, with its path.
#[test]
fn the_size_caps_are_exact() {
    // ADR 0009 section 8.3, written out so that changing a constant fails the test.
    assert_eq!((MAX_CERT_BYTES, MAX_KEY_BYTES), (64 * 1024, 16 * 1024));
    let (pki, d) = (Pki::new(), dir());
    let leaf = pki.leaf();
    let files = write_pair(d.path(), &leaf);
    let junk = |n: u64| vec![b'A'; usize::try_from(n).unwrap()];
    for (what, cap) in [("certificate", MAX_CERT_BYTES), ("key", MAX_KEY_BYTES)] {
        let is_cert = what == "certificate";
        let (target, mode) = if is_cert {
            (&files.cert, 0o644)
        } else {
            (&files.key, 0o600)
        };
        write_file(target, &junk(cap), mode);
        let e = load(&files).unwrap_err();
        assert!(
            matches!(e, TlsFileError::Identity { .. }),
            "{what} at the cap: {e:?}"
        );
        write_file(target, &junk(cap + 1), mode);
        let e = load(&files).unwrap_err();
        assert!(
            matches!(&e, TlsFileError::TooLarge { what: w, len, cap: c, path }
                if *w == what && *len == cap + 1 && *c == cap && path == target),
            "{what} over the cap: {e:?}"
        );
        // Put the good file back for the next round.
        write_file(&files.cert, leaf.cert_pem.as_bytes(), 0o644);
        write_file(&files.key, leaf.key_pem.as_bytes(), 0o600);
    }
}

/// A file that is shorter than its `fstat` said (it was truncated between the two) is a read
/// error naming the file, not a short key.
#[test]
fn a_file_that_shrank_after_its_stat_is_a_read_error_naming_the_path() {
    let d = dir();
    let path = d.path().join("key.pem");
    write_file(&path, b"0123456789", 0o600);
    let (file, mut print) = open_key(&path).unwrap();
    assert_eq!(print.size, 10);
    print.size = 100;
    let e = read_secret(file, print, MAX_KEY_BYTES, ("key", &path)).unwrap_err();
    assert!(
        matches!(&e, TlsFileError::Read { what: "key", path: p, source }
            if p == &path && source.kind() == io::ErrorKind::UnexpectedEof),
        "{e:?}"
    );
    assert!(chain(&e).contains(path.to_str().unwrap()));
}

#[test]
fn an_unusable_key_is_an_identity_error_that_never_carries_the_key() {
    let (pki, d) = (Pki::new(), dir());
    let (a, b) = (pki.leaf(), pki.leaf());
    let files = write_pair(d.path(), &a);
    let marker = "QUtFWVNFQ1JFVEtFWVNFQ1JFVEtFWVNFQ1JFVA";
    let secret_pem = format!("-----BEGIN PRIVATE KEY-----\n{marker}\n-----END PRIVATE KEY-----\n");
    let encrypted = format!(
        "-----BEGIN ENCRYPTED PRIVATE KEY-----\n{marker}\n-----END ENCRYPTED PRIVATE KEY-----\n"
    );
    let cases: [(&str, &str); 4] = [
        ("unparseable", &secret_pem),
        ("encrypted", &encrypted),
        ("empty", ""),
        ("mismatch", &b.key_pem),
    ];
    for (name, key_text) in cases {
        write_file(&files.key, key_text.as_bytes(), 0o600);
        let e = load(&files).unwrap_err();
        let TlsFileError::Identity { cert, key, source } = &e else {
            panic!("{name}: {e:?}");
        };
        assert_eq!((cert, key), (&files.cert, &files.key));
        match name {
            "encrypted" => assert_eq!(source, &TlsPolicyError::EncryptedPrivateKey),
            "mismatch" => assert_eq!(source, &TlsPolicyError::KeyMismatch),
            _ => {}
        }
        let text = format!("{} | {e:?}", chain(&e));
        assert!(!text.contains(marker), "{name}: {text}");
        assert!(text.contains(files.key.to_str().unwrap()), "{name}: {text}");
    }
}

fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0_u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(
                    A[usize::try_from((n >> (18 - 6 * i)) & 63).unwrap()],
                ));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// One DER element: (tag, content, rest).
fn tlv(der: &[u8]) -> (u8, &[u8], &[u8]) {
    let (tag, len_byte) = (der[0], der[1]);
    let (len, header) = if len_byte < 0x80 {
        (usize::from(len_byte), 2)
    } else {
        let n = usize::from(len_byte & 0x7f);
        (
            der[2..2 + n]
                .iter()
                .fold(0, |l, b| (l << 8) | usize::from(*b)),
            2 + n,
        )
    };
    (tag, &der[header..header + len], &der[header + len..])
}

/// ADR 0016 obligation 3 (re-observation of ADR 0009 M2 with `aws_lc_rs`): a SEC1 `EC PRIVATE KEY`
/// loads, like the PKCS#8 form of the same key.
#[test]
fn a_sec1_ec_private_key_loads() {
    let (pki, d) = (Pki::new(), dir());
    let leaf = pki.leaf();
    let files = write_pair(d.path(), &leaf);
    // PKCS#8 { version, algorithm, OCTET STRING { ECPrivateKey } }: the SEC1 form is the OCTET STRING's content.
    let (_, pkcs8, _) = tlv(&leaf.key_der);
    let (_, _version, rest) = tlv(pkcs8);
    let (_, _algorithm, rest) = tlv(rest);
    let (tag, sec1, _) = tlv(rest);
    assert_eq!(tag, 0x04);
    assert_eq!(
        sec1.first(),
        Some(&0x30),
        "the content is the ECPrivateKey SEQUENCE"
    );
    let pem = format!(
        "-----BEGIN EC PRIVATE KEY-----\n{}\n-----END EC PRIVATE KEY-----\n",
        base64(sec1)
    );
    write_file(&files.key, pem.as_bytes(), 0o600);
    let loaded = load(&files);
    assert!(loaded.is_ok(), "{:?}", loaded.err());
}

// ---- reload ----

fn reloader(files: &TlsFiles) -> (Reloader, ServerTlsConfig) {
    let loaded = load(files).unwrap();
    let config = ServerTlsConfig::new(&loaded.identity).unwrap();
    let reloader = Reloader {
        files: files.clone(),
        config: config.clone(),
        loaded: loaded.print,
        failed: None,
    };
    (reloader, config)
}

/// The end-entity certificate `config` serves a new connection (DER).
fn served(pki: &Pki, config: &ServerTlsConfig) -> Vec<u8> {
    pki.client(&[b"http/1.1"])
        .handshake(config)
        .unwrap()
        .server_leaf_der
        .unwrap()
}

#[test]
fn a_changed_pair_is_served_to_new_connections_and_an_unchanged_one_is_left_alone() {
    let _serial = SERIAL.blocking_lock();
    let (pki, d) = (Pki::new(), dir());
    let files = write_pair(d.path(), &pki.leaf());
    let (mut r, config) = reloader(&files);
    let first = served(&pki, &config);
    assert_eq!(r.check(false), Reload::Unchanged);
    // SIGHUP reloads even when nothing changed.
    assert_eq!(r.check(true), Reload::Reloaded);
    assert_eq!(served(&pki, &config), first);
    let next = pki.leaf();
    replace(&files.cert, next.cert_pem.as_bytes(), 0o644);
    replace(&files.key, next.key_pem.as_bytes(), 0o600);
    assert_eq!(r.check(false), Reload::Reloaded);
    assert_ne!(served(&pki, &config), first);
    assert_eq!(r.check(false), Reload::Unchanged);
}

/// Each component of the fingerprint alone is a change (ADR 0009 section 8.6): the size, the
/// modification time and the inode. (`dev` cannot be varied in a test; `ctime` follows every
/// other change, so it is not isolated either.)
#[test]
fn each_fingerprint_component_alone_triggers_a_reload() {
    let _serial = SERIAL.blocking_lock();
    let (pki, d) = (Pki::new(), dir());
    let leaf = pki.leaf();
    for file in ["cert", "key"] {
        let files = write_pair(d.path(), &leaf);
        let (path, mode) = if file == "cert" {
            (files.cert.clone(), 0o644)
        } else {
            (files.key.clone(), 0o600)
        };
        let (mut r, _config) = reloader(&files);
        // Size: a trailing newline, in place.
        let mut text = fs::read(&path).unwrap();
        text.push(b'\n');
        write_file(&path, &text, mode);
        assert_eq!(r.check(false), Reload::Reloaded, "{file}: size");
        // Modification time: the same bytes, another mtime.
        let f = fs::File::options().write(true).open(&path).unwrap();
        let mtime = f.metadata().unwrap().modified().unwrap();
        f.set_modified(mtime + Duration::from_secs(5)).unwrap();
        drop(f);
        assert_eq!(r.check(false), Reload::Reloaded, "{file}: mtime");
        // Inode: a copy of the same bytes under the same name, with the same mtime and size.
        let mtime = fs::metadata(&path).unwrap().modified().unwrap();
        let bytes = fs::read(&path).unwrap();
        replace(&path, &bytes, mode);
        let f = fs::File::options().write(true).open(&path).unwrap();
        f.set_modified(mtime).unwrap();
        drop(f);
        assert_eq!(r.check(false), Reload::Reloaded, "{file}: inode");
        assert_eq!(r.check(false), Reload::Unchanged, "{file}: settled");
    }
}

/// A half-replaced pair keeps the old identity, and the pair completes on a later check.
#[test]
fn a_half_replaced_pair_keeps_the_old_certificate_until_the_pair_is_complete() {
    let _serial = SERIAL.blocking_lock();
    let (pki, d) = (Pki::new(), dir());
    let files = write_pair(d.path(), &pki.leaf());
    let (mut r, config) = reloader(&files);
    let first = served(&pki, &config);
    let next = pki.leaf();
    replace(&files.key, next.key_pem.as_bytes(), 0o600);
    assert_eq!(r.check(false), Reload::Failed);
    assert_eq!(served(&pki, &config), first);
    // Still retried on the next poll, still failing.
    assert_eq!(r.check(false), Reload::Failed);
    replace(&files.cert, next.cert_pem.as_bytes(), 0o644);
    assert_eq!(r.check(false), Reload::Reloaded);
    assert_ne!(served(&pki, &config), first);
}

/// Every refusal of the loader also refuses a reload and keeps the old identity: a key opened up
/// to the group, a certificate that vanished (the symlink swap is in `adv_295`).
#[test]
fn a_reload_refused_by_the_loader_keeps_the_old_certificate() {
    let _serial = SERIAL.blocking_lock();
    let (pki, d) = (Pki::new(), dir());
    let files = write_pair(d.path(), &pki.leaf());
    let (mut r, config) = reloader(&files);
    let first = served(&pki, &config);
    fs::set_permissions(&files.key, fs::Permissions::from_mode(0o640)).unwrap();
    assert_eq!(r.check(false), Reload::Failed);
    assert_eq!(r.check(true), Reload::Failed);
    fs::set_permissions(&files.key, fs::Permissions::from_mode(0o600)).unwrap();
    fs::remove_file(&files.cert).unwrap();
    assert_eq!(r.check(false), Reload::Failed);
    assert_eq!(served(&pki, &config), first);
}

/// One `warn` per failing state (fingerprints and cause), one on every `SIGHUP`, never a secret.
#[test]
fn a_failing_reload_is_logged_once_per_failing_state_and_on_every_hangup() {
    let _serial = SERIAL.blocking_lock();
    let (pki, d) = (Pki::new(), dir());
    let files = write_pair(d.path(), &pki.leaf());
    let (mut r, _config) = reloader(&files);
    let capture = Capture::default();
    let _guard = tracing::subscriber::set_default(capture.subscriber());
    let lines = || {
        capture
            .text()
            .matches("TLS certificate reload failed")
            .count()
    };
    let other = pki.leaf();
    replace(&files.key, other.key_pem.as_bytes(), 0o600);
    for _ in 0..4 {
        assert_eq!(r.check(false), Reload::Failed);
    }
    assert_eq!(lines(), 1, "{}", capture.text());
    // The files change and still fail: a new state, a new line.
    let third = pki.leaf();
    replace(&files.key, third.key_pem.as_bytes(), 0o600);
    assert_eq!(r.check(false), Reload::Failed);
    assert_eq!(r.check(false), Reload::Failed);
    assert_eq!(lines(), 2);
    // SIGHUP: every time.
    assert_eq!(r.check(true), Reload::Failed);
    assert_eq!(r.check(true), Reload::Failed);
    assert_eq!(lines(), 4);
    let text = capture.text();
    assert!(text.contains("WARN"), "{text}");
    assert!(!text.contains("BEGIN"), "{text}");
    for line in third.key_pem.lines().filter(|l| l.len() > 20) {
        assert!(!text.contains(line));
    }
    // A reload that works is said once, at info, and clears the failure.
    replace(&files.cert, third.cert_pem.as_bytes(), 0o644);
    assert_eq!(r.check(false), Reload::Reloaded);
    assert_eq!(capture.text().matches("reloaded").count(), 1);
}

// ---- the watch loop, on a paused clock ----

struct Hup(mpsc::UnboundedReceiver<()>);

impl Hangup for Hup {
    async fn hangup(&mut self) {
        if self.0.recv().await.is_none() {
            std::future::pending::<()>().await;
        }
    }
}

const POLL: Duration = Duration::from_secs(60);

struct Watched {
    pki: Pki,
    files: TlsFiles,
    config: ServerTlsConfig,
    first: Vec<u8>,
    hup: mpsc::UnboundedSender<()>,
    task: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}

impl Watched {
    fn start() -> Self {
        let (pki, d) = (Pki::new(), dir());
        let files = write_pair(d.path(), &pki.leaf());
        let (reloader, config) = reloader(&files);
        let first = served(&pki, &config);
        let (hup, rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(watch(reloader, POLL, Hup(rx)));
        Self {
            pki,
            files,
            config,
            first,
            hup,
            task,
            _dir: d,
        }
    }

    /// Replaces the pair, then waits (on the virtual clock, in `step`s: every look is a whole TLS handshake) until the new one is
    /// served; the virtual time that took.
    async fn replace_and_wait(&self, step: Duration) -> Duration {
        let next = self.pki.leaf();
        replace(&self.files.cert, next.cert_pem.as_bytes(), 0o644);
        replace(&self.files.key, next.key_pem.as_bytes(), 0o600);
        let from = Instant::now();
        tokio::time::timeout(Duration::from_secs(600), async {
            while served(&self.pki, &self.config) == self.first {
                tokio::time::sleep(step).await;
            }
        })
        .await
        .expect("the new certificate was never served");
        from.elapsed()
    }
}

/// The fingerprint poll picks a replaced pair up at the poll interval, and not before.
#[tokio::test(start_paused = true)]
async fn the_poll_reloads_a_replaced_pair_at_the_poll_interval_and_not_before() {
    let _serial = SERIAL.lock().await;
    assert_eq!(RELOAD_POLL, Duration::from_secs(60));
    let w = Watched::start();
    let took = w.replace_and_wait(Duration::from_secs(1)).await;
    assert!(took >= POLL, "{took:?}");
    assert!(took <= POLL + Duration::from_secs(3), "{took:?}");
    w.task.abort();
}

/// SIGHUP reloads at once, without waiting for the poll.
#[tokio::test(start_paused = true)]
async fn a_hangup_reloads_at_once() {
    let _serial = SERIAL.lock().await;
    let w = Watched::start();
    w.hup.send(()).unwrap();
    let took = w.replace_and_wait(Duration::from_millis(100)).await;
    assert!(took < Duration::from_secs(10), "{took:?}");
    w.task.abort();
}

/// Reloading goes on after a failed reload, at the next poll.
#[tokio::test(start_paused = true)]
async fn the_loop_survives_a_failed_reload_and_retries_at_the_next_poll() {
    let _serial = SERIAL.lock().await;
    let w = Watched::start();
    // A half pair: the loop keeps the old one...
    let next = w.pki.leaf();
    replace(&w.files.key, next.key_pem.as_bytes(), 0o600);
    tokio::time::sleep(POLL + Duration::from_secs(1)).await;
    assert_eq!(served(&w.pki, &w.config), w.first);
    // ... and completes it at the poll after the certificate arrives.
    replace(&w.files.cert, next.cert_pem.as_bytes(), 0o644);
    let from = Instant::now();
    tokio::time::timeout(Duration::from_secs(600), async {
        while served(&w.pki, &w.config) == w.first {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .unwrap();
    assert!(from.elapsed() <= POLL + Duration::from_secs(3));
    assert!(!w.task.is_finished());
    w.task.abort();
}

// ---- the health probe's loader ----

#[test]
fn the_probe_loads_the_first_certificate_with_no_mode_check() {
    let (pki, d) = (Pki::new(), dir());
    let leaf = pki.leaf();
    let files = write_pair(d.path(), &leaf);
    for mode in [0o600, 0o644, 0o666] {
        fs::set_permissions(&files.cert, fs::Permissions::from_mode(mode)).unwrap();
        assert!(load_leaf(&files.cert).is_ok(), "mode {mode:o}");
    }
}

/// The probe's file rules are the server's (ADR 0016 4a obligation 4): symlink, missing, wrong
/// owner, unreadable, over the cap, not a certificate; each names the path.
#[test]
fn the_probe_refuses_a_symlink_a_missing_a_foreign_an_unreadable_an_oversized_and_a_garbage_file() {
    let (pki, d) = (Pki::new(), dir());
    let files = write_pair(d.path(), &pki.leaf());
    let path = files.cert.clone();
    let named = |e: &TlsFileError| chain(e).contains(path.to_str().unwrap());

    let real = d.path().join("real.pem");
    fs::rename(&path, &real).unwrap();
    symlink(&real, &path).unwrap();
    let e = load_leaf(&path).unwrap_err();
    assert!(
        matches!(
            &e,
            TlsFileError::Cert {
                source: FsError::Symlink,
                ..
            }
        ) && named(&e),
        "{e:?}"
    );
    fs::remove_file(&path).unwrap();

    let e = load_leaf(&path).unwrap_err();
    assert!(
        matches!(&e, TlsFileError::Cert { source, .. } if source.is_not_found()) && named(&e),
        "{e:?}"
    );

    write_file(
        &path,
        &vec![b'A'; usize::try_from(MAX_CERT_BYTES).unwrap() + 1],
        0o644,
    );
    let e = load_leaf(&path).unwrap_err();
    assert!(
        matches!(
            &e,
            TlsFileError::TooLarge {
                what: "certificate",
                ..
            }
        ) && named(&e),
        "{e:?}"
    );

    write_file(&path, b"not a certificate\n", 0o644);
    let e = load_leaf(&path).unwrap_err();
    assert!(
        matches!(&e, TlsFileError::Leaf { .. }) && named(&e),
        "{e:?}"
    );

    if !rustix::process::geteuid().is_root() {
        write_file(&path, b"x", 0o000);
        let e = load_leaf(&path).unwrap_err();
        assert!(
            matches!(&e, TlsFileError::Cert { .. }) && named(&e),
            "{e:?}"
        );
        let e = load_leaf(Path::new("/etc/passwd")).unwrap_err();
        assert!(
            matches!(e, TlsFileError::CertOwner { found: 0, .. }),
            "{e:?}"
        );
    }
}

/// ADR 0009 section 8.3, exactly one key: a second private-key block is refused whichever
/// order and whatever sits between (a certificate, text), with `KeyCount` naming the key file's
/// path and the count and never the key; one key among surrounding text still loads.
#[test]
fn a_key_file_with_more_than_one_private_key_is_refused_with_a_typed_error_naming_the_path() {
    let (pki, d) = (Pki::new(), dir());
    let (a, b) = (pki.leaf(), pki.leaf());
    let files = write_pair(d.path(), &a);
    let (one, two) = (&a.key_pem, &b.key_pem);
    let cases = [
        (format!("{one}{two}"), 2),
        (format!("{two}{one}"), 2),
        (format!("{one}{}\njunk\n{two}", a.cert_pem), 2),
        (format!("{one}{one}{two}"), 3),
        // Line ends the parser splits on (the PEM parser splits on `\n` and on `\r`).
        (format!("{one}{two}").replace('\n', "\r"), 2),
        (format!("{one}{two}").replace('\n', "\r\n"), 2),
        (format!("{one}{}", two.replace('\n', "\r")), 2),
        (format!("{}{two}", one.replace('\n', "\r")), 2),
        // Spaces inside the closing dashes of a BEGIN line (the parser skips them).
        (
            format!(
                "{one}{}",
                two.replacen("PRIVATE KEY-----", "PRIVATE KEY--- --", 1)
            ),
            2,
        ),
        (
            format!(
                "{}{two}",
                one.replacen("PRIVATE KEY-----", "PRIVATE KEY---- -", 1)
            ),
            2,
        ),
    ];
    for (text, count) in cases {
        write_file(&files.key, text.as_bytes(), 0o600);
        match load(&files) {
            Err(TlsFileError::KeyCount { path, found }) => {
                assert_eq!((path, found), (files.key.clone(), count));
            }
            other => panic!("expected KeyCount, got {other:?}"),
        }
        let said = chain(&load(&files).unwrap_err());
        assert!(said.contains("key.pem"), "{said}");
        let body = one.lines().nth(1).unwrap();
        assert!(
            !said.contains(body),
            "the key leaked into the error: {said}"
        );
    }
    let one_among_text = format!("Bag Attributes\n{one}trailing text\n");
    write_file(&files.key, one_among_text.as_bytes(), 0o600);
    load(&files).unwrap();
}

/// The lines of `pem` that `keep` accepts, each ended by `\n`.
fn pem_lines(pem: &str, keep: impl Fn(&str) -> bool) -> String {
    pem.lines()
        .filter(|l| keep(l))
        .fold(String::new(), |mut acc, l| {
            acc.push_str(l);
            acc.push('\n');
            acc
        })
}

/// Fail closed (#702 rounds 3 and 4): a section the parser cannot read anywhere in the key file (even after a
/// good key) or an encrypted key anywhere (beside a plain key or not) is refused with the typed
/// identity error, never loaded as the first key, and the error carries no key material.
#[test]
fn a_key_file_with_an_unreadable_section_or_an_encrypted_key_is_refused() {
    let (pki, d) = (Pki::new(), dir());
    let (a, b) = (pki.leaf(), pki.leaf());
    let files = write_pair(d.path(), &a);
    let (one, two) = (&a.key_pem, &b.key_pem);
    let encrypted = two.replace("PRIVATE KEY", "ENCRYPTED PRIVATE KEY");
    let body = two
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .fold(String::new(), |mut acc, l| {
            acc.push_str(l);
            acc.push('\n');
            acc
        });
    let legacy = format!(
        "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\n\
         DEK-Info: AES-128-CBC,00112233445566778899AABBCCDDEEFF\n\n{body}-----END RSA PRIVATE KEY-----\n"
    );
    let bad_cert = a.cert_pem.replacen("\nMII", "\nM!I", 1);
    let spaced_encrypted = encrypted.replacen(
        "ENCRYPTED PRIVATE KEY-----",
        "ENCRYPTED PRIVATE KEY--- --",
        1,
    );
    let lower_encrypted = two.replace("PRIVATE KEY", "encrypted private key");
    let openssh =
        format!("-----BEGIN OPENSSH PRIVATE KEY-----\n{body}-----END OPENSSH PRIVATE KEY-----\n");
    let dsa = two.replace("PRIVATE KEY", "DSA PRIVATE KEY");
    let a_no_end = pem_lines(one, |l| !l.starts_with("-----END "));
    // A 138-byte P-256 key has no base64 padding, so A's and B's lines join into one valid section.
    let a_body = pem_lines(one, |l| !l.starts_with("-----"));
    let single_glued =
        format!("-----BEGIN PRIVATE KEY-----\n{a_body}{body}-----END PRIVATE KEY-----\n");
    let cases = [
        (format!("{one}-----BEGIN CERTIFICATE----\n{two}"), false),
        (format!("{one}-----BEGIN PRIVATE KEY----\n{two}"), false),
        (format!("{one}{bad_cert}{two}"), false),
        (
            format!("{one}-----BEGIN PRIVATE KEY-----\n!!!!\n-----END PRIVATE KEY-----\n{two}"),
            false,
        ),
        (format!("{one}-----BEGIN PRIVATE KEY-----\nAAAA\n"), false),
        (encrypted.clone(), true),
        (format!("{one}{encrypted}"), true),
        (format!("{encrypted}{one}"), true),
        (format!("{one}{legacy}"), true),
        (legacy.clone(), true),
        (format!("{one}{spaced_encrypted}"), true),
        (format!("{spaced_encrypted}{one}"), true),
        (format!("{one}{lower_encrypted}"), true),
        (format!("{one}{openssh}"), false),
        (format!("{openssh}{one}"), false),
        (format!("{one}{dsa}"), false),
        // Glued keys (#702 round 4): key A without its END line then key B; one section holding A then B.
        (format!("{a_no_end}{two}"), false),
        (single_glued, false),
    ];
    for (text, is_encrypted) in cases {
        write_file(&files.key, text.as_bytes(), 0o600);
        match load(&files) {
            Err(TlsFileError::Identity { source, .. }) => {
                assert_eq!(
                    matches!(source, TlsPolicyError::EncryptedPrivateKey),
                    is_encrypted,
                    "{source:?}"
                );
                assert!(
                    is_encrypted || matches!(source, TlsPolicyError::BadPrivateKeyPem { .. }),
                    "{source:?}"
                );
            }
            other => panic!("expected an Identity refusal, got {other:?}"),
        }
        let said = chain(&load(&files).unwrap_err());
        assert!(!said.contains(body.lines().next().unwrap()), "{said}");
    }
}

/// A section that starts before the previous one ends (#702 round 5), in both orders and for each kind of section
/// that follows, is refused with exactly the fixed open-section cause (no key bytes), at load and as a typed
/// identity error.
#[test]
fn a_section_starting_inside_an_open_one_is_refused_with_the_exact_cause() {
    let (pki, d) = (Pki::new(), dir());
    let (a, b) = (pki.leaf(), pki.leaf());
    let files = write_pair(d.path(), &a);
    let (one, two) = (&a.key_pem, &b.key_pem);
    let (a_open, b_open) = (
        pem_lines(one, |l| !l.starts_with("-----END ")),
        pem_lines(two, |l| !l.starts_with("-----END ")),
    );
    for next in [
        "-----BEGIN X-----\n-----END X-----\n",
        "-----BEGIN PUBLIC KEY-----\n-----END PUBLIC KEY-----\n",
        a.cert_pem.as_str(),
    ] {
        for text in [
            format!("{one}{b_open}{next}"),
            format!("{a_open}{next}{two}"),
        ] {
            write_file(&files.key, text.as_bytes(), 0o600);
            match load(&files) {
                Err(TlsFileError::Identity {
                    source: TlsPolicyError::BadPrivateKeyPem { cause },
                    ..
                }) => assert_eq!(cause, "a pem section starts before the previous one ends"),
                other => panic!("expected the open-section refusal, got {other:?}"),
            }
        }
    }
}

mod adv_295;
mod adv_702;
mod adv_702_r2;
mod adv_702_r3;
mod adv_702_r4;
