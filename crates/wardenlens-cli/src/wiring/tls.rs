//! The TLS listener of `serve` (#295, ADR 0009 section 8): the certificate and key files, the
//! listener that terminates TLS with `wardenlens-tls`'s acceptor (ADR 0016), and the reload.
//!
//! * **Loading** (section 8.3): the key is opened through `wardenlens-fsutil`'s private-file
//!   check (regular, no final-component symlink, owned by the service user, no group or other
//!   access) and the certificate through its regular-file open plus the owner check (it may be
//!   world-readable). Every check and the read use **one descriptor**. Size caps: the chain at
//!   most 64 KiB, the key at most 16 KiB (the 4-certificate cap is `wardenlens-tls`'s). The key
//!   file holds **exactly one key**: a second private-key section, as the PEM parser itself counts
//!   them (`wardenlens_tls::private_key_section_count`), is refused
//!   ([`TlsFileError::KeyCount`], naming the path) before the parse, because the parser would take
//!   the first and ignore the rest. An encrypted key anywhere in the file, a `BEGIN` label naming a private key of an
//!   unknown kind, a section the parser cannot read and a key section with data after the key are refused in the same
//!   place, before the parse, as [`TlsFileError::Identity`] (the source is a `wardenlens_tls::TlsPolicyError` with
//!   fixed text, never key bytes).
//!   The key bytes are read into a `secrecy` box in a single allocation (no copy is left behind)
//!   and zeroized when it drops, which is right after `ServerIdentity::from_pem`. An error names the
//!   file's **path** and the rule that failed, never its content.
//! * **Reload** (section 8.6): on `SIGHUP` and when a fingerprint of either file (`dev`, `ino`,
//!   `size`, `mtime_ns`, `ctime_ns`, taken from the descriptor just opened) differs from the loaded
//!   one, polled every [`RELOAD_POLL`]. A failed reload keeps the old certificate, is logged at
//!   `warn` once per failing fingerprint (always on `SIGHUP`), and is retried every poll. Open
//!   connections keep their certificate. Timestamp-granularity residual: two writes inside one
//!   clock tick with an equal size go unnoticed until `SIGHUP`.
//! * **The listener** does no handshake itself: it hands the acceptor to the accept loop, which
//!   runs one handshake per connection task under the permit and the header timeout (`http`).

use std::fs::{File, Metadata};
use std::future::Future;
use std::io::{self, Read};
use std::net::SocketAddr;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use secrecy::{ExposeSecret, ExposeSecretMut, SecretBox};
use tokio::net::{TcpListener, TcpStream};
use tokio::signal::unix::Signal;
use wardenlens_fsutil::{FsError, open_existing_private_file, open_regular_nofollow};
use wardenlens_tls::{
    ExpectedLeaf, ServerIdentity, ServerTlsConfig, TlsAcceptor, TlsPolicyError,
    private_key_section_count,
};

use super::AbortOnDrop;
use super::http::Accept;

/// How often the files' fingerprints are compared with the loaded ones (ADR 0009 section 8.6).
pub(crate) const RELOAD_POLL: Duration = Duration::from_secs(60);
/// The most a certificate chain file may hold (ADR 0009 section 8.3).
pub(crate) const MAX_CERT_BYTES: u64 = 64 * 1024;
/// The most a key file may hold (ADR 0009 section 8.3).
pub(crate) const MAX_KEY_BYTES: u64 = 16 * 1024;

/// Why the certificate and key cannot be used. Every variant names a path, never content.
#[derive(Debug, thiserror::Error)]
pub(crate) enum TlsFileError {
    /// The key file failed the private-file checks (symlink, not regular, owner, group or other access) or the open.
    #[error("the TLS key file {path:?} cannot be used")]
    Key {
        path: PathBuf,
        #[source]
        source: FsError,
    },
    /// The certificate file failed the open (symlink, not regular, unreadable).
    #[error("the TLS certificate file {path:?} cannot be used")]
    Cert {
        path: PathBuf,
        #[source]
        source: FsError,
    },
    /// The certificate file is not owned by the service user.
    #[error("the TLS certificate file {path:?} is owned by uid {found}, expected {expected}")]
    CertOwner {
        path: PathBuf,
        found: u32,
        expected: u32,
    },
    /// The key file holds more than one private key (ADR 0009 section 8.3: exactly one).
    #[error("the TLS key file {path:?} holds {found} private keys, exactly one is allowed")]
    KeyCount { path: PathBuf, found: usize },
    /// A file is over its size cap; it was not read.
    #[error("the TLS {what} file {path:?} is {len} bytes, over the {cap}-byte cap")]
    TooLarge {
        what: &'static str,
        path: PathBuf,
        len: u64,
        cap: u64,
    },
    /// Reading an opened file failed.
    #[error("the TLS {what} file {path:?} cannot be read")]
    Read {
        what: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    /// The certificate file was read but its first certificate is not usable as the health probe's pin.
    #[error("the TLS certificate {path:?} cannot be used as the health probe's pinned leaf")]
    Leaf {
        path: PathBuf,
        #[source]
        source: TlsPolicyError,
    },
    /// The files were read but do not make a usable identity (malformed, encrypted key, key not the certificate's).
    #[error("the TLS certificate {cert:?} and key {key:?} do not make a usable identity")]
    Identity {
        cert: PathBuf,
        key: PathBuf,
        #[source]
        source: TlsPolicyError,
    },
}

/// The configured certificate chain and key paths (`api.tls_cert_file`, `api.tls_key_file`).
#[derive(Debug, Clone)]
pub(crate) struct TlsFiles {
    cert: PathBuf,
    key: PathBuf,
}

impl TlsFiles {
    pub(crate) fn new(cert: &Path, key: &Path) -> Self {
        Self {
            cert: cert.to_path_buf(),
            key: key.to_path_buf(),
        }
    }
}

/// What identifies a file's state (ADR 0009 section 8.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Print {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

impl Print {
    fn of(meta: &Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.len(),
            mtime: (meta.mtime(), meta.mtime_nsec()),
            ctime: (meta.ctime(), meta.ctime_nsec()),
        }
    }
}

/// The fingerprints of the certificate and the key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PairPrint {
    cert: Print,
    key: Print,
}

/// A loaded identity and the fingerprints of the files it was read from.
#[derive(Debug)]
pub(crate) struct Loaded {
    identity: ServerIdentity,
    print: PairPrint,
}

fn open_cert(path: &Path) -> Result<(File, Print), TlsFileError> {
    let (file, stat) = open_regular_nofollow(path).map_err(|source| TlsFileError::Cert {
        path: path.to_path_buf(),
        source,
    })?;
    let expected = rustix::process::geteuid().as_raw();
    if stat.uid != expected {
        return Err(TlsFileError::CertOwner {
            path: path.to_path_buf(),
            found: stat.uid,
            expected,
        });
    }
    let print = print_of(&file, "certificate", path)?;
    Ok((file, print))
}

fn open_key(path: &Path) -> Result<(File, Print), TlsFileError> {
    let file = open_existing_private_file(path)
        .map_err(|source| TlsFileError::Key {
            path: path.to_path_buf(),
            source,
        })?
        .into_file();
    let print = print_of(&file, "key", path)?;
    Ok((file, print))
}

/// `fstat` on the descriptor (never a path `stat`).
fn print_of(file: &File, what: &'static str, path: &Path) -> Result<Print, TlsFileError> {
    file.metadata()
        .map(|m| Print::of(&m))
        .map_err(|source| TlsFileError::Read {
            what,
            path: path.to_path_buf(),
            source,
        })
}

/// Reads exactly the `print.size` bytes of an opened file into a `secrecy` box, in one
/// allocation: nothing is copied by a growing buffer, and the box zeroizes on drop. Over `cap`
/// it reads nothing.
fn read_secret(
    mut file: File,
    print: Print,
    cap: u64,
    (what, path): (&'static str, &Path),
) -> Result<SecretBox<Vec<u8>>, TlsFileError> {
    if print.size > cap {
        return Err(TlsFileError::TooLarge {
            what,
            path: path.to_path_buf(),
            len: print.size,
            cap,
        });
    }
    let read_failed = |source| TlsFileError::Read {
        what,
        path: path.to_path_buf(),
        source,
    };
    let len = usize::try_from(print.size).map_err(|_| TlsFileError::TooLarge {
        what,
        path: path.to_path_buf(),
        len: print.size,
        cap,
    })?;
    let mut secret = SecretBox::new(Box::new(Vec::with_capacity(len)));
    let buffer = secret.expose_secret_mut();
    buffer.resize(len, 0);
    file.read_exact(buffer).map_err(read_failed)?;
    Ok(secret)
}

/// Loads the certificate chain and the key and builds the identity.
///
/// # Errors
/// [`TlsFileError`]: a file that fails its checks, is over its cap or unreadable, or an identity
/// `wardenlens-tls` refuses.
pub(crate) fn load(files: &TlsFiles) -> Result<Loaded, TlsFileError> {
    let (cert_file, cert_print) = open_cert(&files.cert)?;
    let (key_file, key_print) = open_key(&files.key)?;
    let cert = read_secret(
        cert_file,
        cert_print,
        MAX_CERT_BYTES,
        ("certificate", &files.cert),
    )?;
    let key = read_secret(key_file, key_print, MAX_KEY_BYTES, ("key", &files.key))?;
    // The rule (exactly one key) is here; the count is the PEM parser's own, so it cannot differ from it.
    let found = private_key_section_count(key.expose_secret()).map_err(|source| {
        TlsFileError::Identity {
            cert: files.cert.clone(),
            key: files.key.clone(),
            source,
        }
    })?;
    if found > 1 {
        return Err(TlsFileError::KeyCount {
            path: files.key.clone(),
            found,
        });
    }
    // The key box is zeroized when it drops at the end of this function, after the identity (which
    // holds the parsed key, opaquely) has been made.
    let identity =
        ServerIdentity::from_pem(cert.expose_secret(), key.expose_secret()).map_err(|source| {
            TlsFileError::Identity {
                cert: files.cert.clone(),
                key: files.key.clone(),
                source,
            }
        })?;
    Ok(Loaded {
        identity,
        print: PairPrint {
            cert: cert_print,
            key: key_print,
        },
    })
}

/// The leaf the health probe pins: the first certificate of `path`, through the same loader as the
/// server (ADR 0016 section 4a): regular file, no final-component symlink, owned by the running
/// user, one descriptor, at most [`MAX_CERT_BYTES`] bytes and 4 certificates. No mode check.
///
/// # Errors
/// [`TlsFileError`]: a file that fails its checks, is over the cap or unreadable, or a certificate
/// that is not one.
pub(crate) fn load_leaf(path: &Path) -> Result<ExpectedLeaf, TlsFileError> {
    let (file, print) = open_cert(path)?;
    let pem = read_secret(file, print, MAX_CERT_BYTES, ("certificate", path))?;
    ExpectedLeaf::from_pem(pem.expose_secret()).map_err(|source| TlsFileError::Leaf {
        path: path.to_path_buf(),
        source,
    })
}

/// The fingerprints of both files as they are now (the same opens and checks as [`load`], no read).
fn prints(files: &TlsFiles) -> Result<PairPrint, TlsFileError> {
    Ok(PairPrint {
        cert: open_cert(&files.cert)?.1,
        key: open_key(&files.key)?.1,
    })
}

/// What one reload check did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reload {
    /// The files match what is loaded.
    Unchanged,
    /// A new identity is served to new connections.
    Reloaded,
    /// The files do not make a usable identity; the old one stays.
    Failed,
}

/// The state of the reload (section 8.6): what is loaded, and the failure already logged.
pub(crate) struct Reloader {
    files: TlsFiles,
    config: ServerTlsConfig,
    loaded: PairPrint,
    /// The fingerprints and cause of the failure last logged: one `warn` per failing state.
    failed: Option<String>,
}

impl Reloader {
    /// One check. `force` (a `SIGHUP`) reloads even when the fingerprints match, and logs a failure each time.
    pub(crate) fn check(&mut self, force: bool) -> Reload {
        let now = prints(&self.files);
        if !force && now.as_ref().is_ok_and(|p| *p == self.loaded) {
            return Reload::Unchanged;
        }
        match load(&self.files) {
            Ok(loaded) => {
                self.config.reload(&loaded.identity);
                self.loaded = loaded.print;
                self.failed = None;
                tracing::info!("TLS certificate and key reloaded");
                Reload::Reloaded
            }
            Err(e) => {
                let state = format!("{:?} {}", now.ok(), crate::commands::error_chain(&e));
                if force || self.failed.as_deref() != Some(&state) {
                    tracing::warn!(
                        error = %crate::commands::error_chain(&e),
                        "TLS certificate reload failed; the certificate in use stays"
                    );
                }
                self.failed = Some(state);
                Reload::Failed
            }
        }
    }
}

/// Where a `SIGHUP` comes from: the process signal, or a test's channel.
pub(crate) trait Hangup: Send + 'static {
    /// Resolves at the next hangup.
    fn hangup(&mut self) -> impl Future<Output = ()> + Send;
}

impl Hangup for Signal {
    async fn hangup(&mut self) {
        if self.recv().await.is_none() {
            std::future::pending::<()>().await;
        }
    }
}

/// Checks the files on every hangup and every `poll`, for ever (the task is aborted with the listener).
/// The file reads run on the blocking pool (PERF-3).
async fn watch<H: Hangup>(mut reloader: Reloader, poll: Duration, mut hup: H) {
    loop {
        let force = tokio::select! {
            () = hup.hangup() => true,
            () = tokio::time::sleep(poll) => false,
        };
        match tokio::task::spawn_blocking(move || {
            let outcome = reloader.check(force);
            (reloader, outcome)
        })
        .await
        {
            Ok((back, _outcome)) => reloader = back,
            Err(e) => {
                tracing::error!(kind = %if e.is_panic() { "panic" } else { "cancelled" }, "the TLS reload check failed; reloading is off");
                return;
            }
        }
    }
}

/// The API listener with TLS: a TCP listener plus the acceptor, and the task that reloads the identity.
pub(crate) struct TlsListener {
    tcp: TcpListener,
    tls: ServerTlsConfig,
    _reload: AbortOnDrop,
}

impl TlsListener {
    /// Builds the TLS config around `loaded`, which it consumes (the first private key is not kept
    /// alive by the caller past a reload), and starts the reload task (`poll`: its interval;
    /// `hup`: its hangup source). Must run inside the runtime.
    ///
    /// # Errors
    /// [`TlsPolicyError`] if `wardenlens-tls` cannot build its config (not expected: the policy is fixed).
    pub(crate) fn start<H: Hangup>(
        tcp: TcpListener,
        loaded: Loaded,
        files: TlsFiles,
        (poll, hup): (Duration, H),
    ) -> Result<Self, TlsPolicyError> {
        let Loaded { identity, print } = loaded;
        let tls = ServerTlsConfig::new(&identity)?;
        // The config holds the key from here; this copy goes now, not with the serve loop.
        drop(identity);
        let reloader = Reloader {
            files,
            config: tls.clone(),
            loaded: print,
            failed: None,
        };
        let task = tokio::spawn(watch(reloader, poll, hup));
        Ok(Self {
            tcp,
            tls,
            _reload: AbortOnDrop(task),
        })
    }
}

impl Accept for TlsListener {
    type Stream = TcpStream;
    const TLS: bool = true;

    async fn accept(&mut self) -> io::Result<TcpStream> {
        TcpListener::accept(&self.tcp)
            .await
            .map(|(stream, _peer)| stream)
    }

    fn peer(stream: &TcpStream) -> Option<SocketAddr> {
        stream.peer_addr().ok()
    }

    fn local_addr(&self) -> Option<SocketAddr> {
        self.tcp.local_addr().ok()
    }

    fn acceptor(&self) -> Option<TlsAcceptor> {
        Some(self.tls.acceptor())
    }
}

#[cfg(test)]
pub(crate) mod tests;
