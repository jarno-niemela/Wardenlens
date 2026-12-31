//! `wardenlens serve` (#68): the service. This module reads the config, the key file, the camera
//! registry and the vault, builds one RTSP source per registered camera, binds `api.listen` and
//! hands everything to [`crate::wiring::run`], which does the wiring (see its module docs).
//!
//! * The config, the key file and the index must be usable, or nothing starts (exit 2; an invalid
//!   config is exit 1, as for the other commands). The process lock is `wardenlens.lock` in the
//!   directory of `database.path`, an exclusive `flock` taken here before `Index::open` and held
//!   until the process exits: a second `serve` over the same state directory exits 2 at once. The
//!   directory is checked (as the index checks it) before the file is created. A second lock
//!   inside the hot root refuses two instances over one hot root (see `wiring`). `Index::open`'s
//!   own `flock` is released after the open, so `token` and `import` (which do not take the process
//!   lock) serialise with the service only through that open. There is one `Index` per process.
//! * A camera with a registered sub path also gets a sub-stream source (same host, login and Basic
//!   opt-in as its main stream) for live view; it is never recorded (see `wiring`).
//! * A camera whose catalogue model lists events of a supported kind gets one event source ([`sources`]). A
//!   Baichuan or Dahua source reads its login from the vault again at every connection attempt ([`credentials`]), so the
//!   key file and the vault must stay readable while the service runs.
//! * A camera whose host is missing from the vault, or whose vault entries cannot be read, is
//!   logged **by id** and skipped; the others run. Its login is decrypted here into the stream
//!   source and the ONVIF event source and goes nowhere else.
//! * SIGTERM or SIGINT stops the service: ingest is cancelled, open segments are flushed and
//!   indexed, and the process exits 0 within 10 s (exit 1 if that deadline is missed, or if the index is
//!   still in use at the end of the stop).
//! * Exit codes: 0 stopped on a signal; 1 an invalid config or a shutdown that overran its
//!   deadline; 2 everything else that prevented start-up.

mod credentials;
mod sources;

use std::io;
use std::path::Path;
use std::process::ExitCode;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use secrecy::{ExposeSecret, SecretString};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use wardenlens_core::camera::{
    Camera, CameraError, CameraId, Credential, DisplayName, Host, RtspPath, StreamRole, StreamSet,
};
use wardenlens_core::config::Config;
use wardenlens_core::entry::EntryKind;
use wardenlens_decode::DecoderCommand;
use wardenlens_fsutil::{FileLock, FsError, PrivateFile, check_parent, open_private_file};
use wardenlens_index::{Index, IndexError};
use wardenlens_ingest::{InstantClock, OpenOptions, RetinaSource};
use wardenlens_secrets::{KeyFile, SecretsError};
use wardenlens_storage::StatvfsUsage;
use wardenlens_vault::{Value, Vault, VaultError};

use self::credentials::read_credential;
use self::sources::{ServeSource, Sources};
use super::import::vault_path;
use super::{Context, report_error};
use crate::config_file::{ConfigFileError, load, resolve_path};
use crate::wiring::{
    Accept, AnalysisTuning, CameraInput, EventInputs, FingerprintKey, FingerprintKeyUnavailable,
    RELOAD_POLL, ServeError, Stopped, SystemClock, TlsFileError, TlsFiles, TlsListener, Tuning,
    clean_budget, load_tls, raise_nofile_limit, release_runtime_within, run,
};

/// Why `serve` failed.
#[derive(Debug, thiserror::Error)]
pub(super) enum CommandError {
    /// The config could not be used.
    #[error(transparent)]
    Config(#[from] ConfigFileError),
    /// The key file does not exist.
    #[error("key file {path:?} does not exist; run `wardenlens secrets init` to create it")]
    KeyMissing { path: std::path::PathBuf },
    /// The key file was refused.
    #[error("the key file cannot be used")]
    Key(#[source] SecretsError),
    /// Another `serve` holds the process lock (`wardenlens.lock` next to the index).
    #[error("another wardenlens instance is running (it holds the process lock)")]
    AlreadyRunning,
    /// The directory of the index (the state directory) is missing or not private.
    #[error("the index directory cannot be used")]
    StateDir(#[source] FsError),
    /// The process lock file cannot be created or locked.
    #[error("the process lock cannot be taken")]
    Lock(#[source] FsError),
    /// The index cannot be opened.
    #[error("the index cannot be opened")]
    Index(#[source] IndexError),
    /// The built-in camera catalogue is invalid (cannot happen; a test pins it).
    #[error("the built-in camera catalogue is invalid")]
    Catalogue(#[source] wardenlens_core::catalogue::CatalogueError),
    /// The registry has cameras and the vault cannot be opened with the key.
    #[error("the vault cannot be used")]
    Vault(#[source] VaultError),
    /// The async runtime or a signal handler could not be set up.
    #[error("the runtime cannot be started")]
    Runtime(#[source] io::Error),
    /// The certificate and key (`api.tls_cert_file`, `api.tls_key_file`) cannot be used (ADR 0009 section 8.3).
    #[error(transparent)]
    Tls(#[from] TlsFileError),
    /// The TLS configuration cannot be built (not expected: the policy is fixed).
    #[error("the TLS configuration cannot be built")]
    TlsConfig(#[source] wardenlens_tls::TlsPolicyError),
    /// `api.listen` cannot be bound.
    #[error("the API address cannot be bound")]
    Bind(#[source] io::Error),
    /// The service refused to start or did not stop in time.
    #[error(transparent)]
    Serve(#[from] ServeError),
}

impl CommandError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::Config(e) => e.exit_code(),
            Self::Serve(ServeError::ShutdownTimeout(_) | ServeError::IndexBusyAtShutdown) => 1,
            _ => 2,
        }
    }
}

pub(crate) fn execute(ctx: &Context<'_>) -> ExitCode {
    match start(ctx) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            report_error(&e, ctx.log_format);
            ExitCode::from(e.exit_code())
        }
    }
}

fn start(ctx: &Context<'_>) -> Result<(), CommandError> {
    let config = load(&resolve_path(ctx.config_flag, ctx.env)?)?;
    if let Err(e) = raise_nofile_limit() {
        tracing::warn!(error = %e, "could not raise the open-file limit");
    }
    let key = load_key(config.key_file())?;
    // Before anything is created or bound: an unusable certificate or key refuses to serve (ADR 0009 section 8.6).
    let tls = config
        .tls_files()
        .map(|(cert_path, key_path)| {
            let files = TlsFiles::new(cert_path, key_path);
            load_tls(&files).map(|loaded| (files, loaded))
        })
        .transpose()?;
    // Before the lock file is created in it: a refused directory gets no file.
    check_parent(state_dir(&config)).map_err(CommandError::StateDir)?;
    // Held (not read) until this function returns, i.e. for the life of the service.
    let _process_lock = take_process_lock(&config)?;
    let index = Index::open(config.database_path()).map_err(CommandError::Index)?;
    let mono = InstantClock::new();
    let CameraSet { cameras, events } =
        camera_set(&config, &index, key, mono, FingerprintKey::random())?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(CommandError::Runtime)?;
    let signalled = Arc::new(OnceLock::new());
    let tuning = Tuning {
        analysis: AnalysisTuning {
            decoder: decoder(),
            ..AnalysisTuning::default()
        },
        ..Tuning::default()
    };
    let limit = tuning.shutdown_deadline;
    let result = runtime.block_on(async {
        let listener = TcpListener::bind(config.listen())
            .await
            .map_err(CommandError::Bind)?;
        let mut term = signal(SignalKind::terminate()).map_err(CommandError::Runtime)?;
        let mut int = signal(SignalKind::interrupt()).map_err(CommandError::Runtime)?;
        let at = Arc::clone(&signalled);
        let shutdown = async move {
            tokio::select! {
                _ = term.recv() => {}
                _ = int.recv() => {}
            }
            // The 10 s of the deadline run from here.
            let _ = at.set(Instant::now());
        };
        tracing::info!(
            port = config.listen().port(),
            tls = tls.is_some(),
            "API listening"
        );
        let parts = Parts {
            config: &config,
            index,
            inputs: (cameras, events),
            shutdown,
            tuning,
        };
        match tls {
            None => Box::pin(serve_on(listener, parts)).await,
            Some((files, loaded)) => {
                // Registered here, in the runtime, before the first request: the default action of SIGHUP ends the process.
                let hup = signal(SignalKind::hangup()).map_err(CommandError::Runtime)?;
                let listener = TlsListener::start(listener, loaded, files, (RELOAD_POLL, hup))
                    .map_err(CommandError::TlsConfig)?;
                Box::pin(serve_on(listener, parts)).await
            }
        }
    });
    finish(runtime, result, signalled.get().copied(), limit)
}

/// The decoder of the video analysis as the container image has it (ADR 0017 section 2).
const DECODER_PROGRAM: &str = "/usr/local/libexec/wardenlens/ffmpeg";

/// How the decoder is started: by this program, which locks itself in and then becomes [`DECODER_PROGRAM`]. Without
/// its own path the service runs without the analysis.
fn decoder() -> Option<DecoderCommand> {
    let launcher = std::env::current_exe()
        .inspect_err(|e| tracing::error!(error = %e, "the path of this program is not known"))
        .ok()?;
    DecoderCommand::new(launcher, DECODER_PROGRAM)
        .inspect_err(|e| tracing::error!(error = %e, "the decoder cannot be started"))
        .ok()
}

/// What [`run`] is given besides the listener.
struct Parts<'a, F> {
    config: &'a Config,
    index: Index,
    inputs: (
        Vec<CameraInput<RetinaSource<SystemClock>>>,
        EventInputs<ServeSource>,
    ),
    shutdown: F,
    tuning: Tuning,
}

/// Runs the service on `listener` (plain, or with TLS).
async fn serve_on<L: Accept, F>(listener: L, parts: Parts<'_, F>) -> Result<Stopped, CommandError>
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    run(
        parts.config,
        parts.index,
        parts.inputs,
        listener,
        parts.shutdown,
        parts.tuning,
        StatvfsUsage,
    )
    .await
    .map_err(CommandError::from)
}

/// The tail of [`start`]: releases the runtime, then reports the result. A clean stop gives
/// blocking leftovers a short grace taken out of what is left of the `limit` since the stop
/// signal (`signalled`); anything else (an overrun, a signal during start-up, a refusal) abandons
/// them, so the exit is never held by blocking tasks (see `release_runtime_within`).
fn finish(
    runtime: tokio::runtime::Runtime,
    result: Result<Stopped, CommandError>,
    signalled: Option<Instant>,
    limit: Duration,
) -> Result<(), CommandError> {
    let budget = signalled.map_or(Duration::ZERO, |at| clean_budget(at, limit, Instant::now()));
    release_runtime_within(runtime, matches!(result, Ok(Stopped::Clean)), budget);
    result.map(|_| ())
}

/// The file name of the process lock, next to the index.
const LOCK_FILE_NAME: &str = "wardenlens.lock";

/// The directory of `database.path`.
fn state_dir(config: &Config) -> &Path {
    match config.database_path().parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

/// Takes the exclusive process lock; `AlreadyRunning` when another description holds it.
fn take_process_lock(config: &Config) -> Result<(PrivateFile, FileLock), CommandError> {
    let file =
        open_private_file(&state_dir(config).join(LOCK_FILE_NAME)).map_err(CommandError::Lock)?;
    match file.try_lock_exclusive().map_err(CommandError::Lock)? {
        Some(lock) => Ok((file, lock)),
        None => Err(CommandError::AlreadyRunning),
    }
}

/// The key file, or a message that points at `secrets init` when it is missing.
fn load_key(path: &Path) -> Result<KeyFile, CommandError> {
    if std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        return Err(CommandError::KeyMissing {
            path: path.to_path_buf(),
        });
    }
    KeyFile::load(path).map_err(CommandError::Key)
}

/// What `serve` runs: one stream source per camera, and the event sources of those whose catalogue
/// model lists events of a supported kind.
pub(super) struct CameraSet {
    pub(super) cameras: Vec<CameraInput<RetinaSource<SystemClock>>>,
    pub(super) events: EventInputs<ServeSource>,
}

/// One stream source per registered camera that the vault can complete. The vault is opened only
/// when there is a camera to read it for, and is dropped (with the key) before the service runs;
/// a Baichuan or Dahua source opens it again for each read.
#[cfg(test)]
pub(super) fn camera_inputs(
    config: &Config,
    index: &Index,
    key: KeyFile,
) -> Result<Vec<CameraInput<RetinaSource<SystemClock>>>, CommandError> {
    camera_set(
        config,
        index,
        key,
        InstantClock::new(),
        FingerprintKey::random(),
    )
    .map(|s| s.cameras)
}

/// The camera inputs and the event sources. `mono` is the origin of the event clock: the engine's
/// deadlines compare the arrivals of every source, so the sources and the engine share it.
/// Without a `fingerprint_key` the Baichuan and Dahua cameras have no event source, and nothing else changes.
pub(super) fn camera_set(
    config: &Config,
    index: &Index,
    key: KeyFile,
    mono: InstantClock,
    fingerprint_key: Result<FingerprintKey, FingerprintKeyUnavailable>,
) -> Result<CameraSet, CommandError> {
    // The catalogue lists the query strings that a stored path may carry (`camera add` stores
    // such paths); with none loaded one row of such a camera would fail the whole listing.
    let catalogue = super::camera::catalogue().map_err(CommandError::Catalogue)?;
    let stored = index
        .list_cameras(&catalogue)
        .map_err(CommandError::Index)?;
    if stored.is_empty() {
        tracing::warn!("no cameras are registered; the service records nothing");
        return Ok(CameraSet {
            cameras: Vec::new(),
            events: EventInputs::new(mono, Vec::new()),
        });
    }
    let vault = Vault::open(&vault_path(config), key).map_err(CommandError::Vault)?;
    let sources = Sources::new(config, &catalogue, mono, fingerprint_key);
    let mut events = Vec::new();
    let mut inputs = Vec::new();
    for s in &stored {
        let record = s.record();
        match read_camera(&vault, record.id()) {
            Ok(secrets) => {
                // A sub path equal to the main path (two profiles on one encoder) is no sub stream: a second
                // session would be a duplicate of the main one at main resolution.
                let streams = record.streams();
                let streams = if streams.sub.as_ref() == Some(&streams.main) {
                    StreamSet::new(streams.main.clone(), None)
                } else {
                    streams.clone()
                };
                let events_input = sources.build(
                    record,
                    (&secrets.host, secrets.credential.as_ref()),
                    events.len(),
                );
                let camera = Camera::new(
                    record.id().clone(),
                    secrets.name,
                    record.model().clone(),
                    secrets.host.clone(),
                    record.port(),
                    streams.clone(),
                )
                .with_allow_basic_auth(record.allow_basic_auth())
                // What the API reports is the source that was built, not a second look at the catalogue.
                .with_event_source(events_input.as_ref().map(|input| input.channel));
                if record.allow_basic_auth() {
                    tracing::warn!(camera = %record.id(), "Basic authentication is allowed for this camera: its password may cross the network in base64 cleartext");
                }
                // The sub session has the same host, login and Basic opt-in as the main (ADR 0008 section 1);
                // its credential copy stays in-process like the main's.
                let source_for = |path: &RtspPath, role| {
                    RetinaSource::new(
                        secrets.host.clone(),
                        record.port(),
                        path.clone(),
                        secrets.credential.clone(),
                        role,
                        SystemClock,
                    )
                    .with_open_options(
                        OpenOptions::default().allow_basic_auth(record.allow_basic_auth()),
                    )
                };
                let source = source_for(&streams.main, StreamRole::Main);
                let sub = streams
                    .sub
                    .as_ref()
                    .map(|path| source_for(path, StreamRole::Sub));
                events.extend(events_input);
                inputs.push(CameraInput {
                    camera,
                    source,
                    sub,
                    registration: Some(s.registration()),
                });
            }
            Err(reason) => {
                tracing::error!(camera = %record.id(), reason, "camera skipped: vault entries unusable");
            }
        }
    }
    let ids: Vec<&str> = inputs.iter().map(|i| i.camera.id().as_str()).collect();
    tracing::info!(cameras = ?ids, "cameras to record");
    Ok(CameraSet {
        cameras: inputs,
        events: EventInputs::new(mono, events),
    })
}

/// What the vault holds of one camera.
struct CameraSecrets {
    host: Host,
    name: DisplayName,
    credential: Option<Credential>,
}

/// Reads `cam:<id>:host`, `:name` and `:credential`. The reason is a fixed word, never a value.
fn read_camera(vault: &Vault, id: &CameraId) -> Result<CameraSecrets, &'static str> {
    let text = |kind: EntryKind| -> Result<SecretString, &'static str> {
        let entry_id = id.entry_id(kind).map_err(|_: CameraError| "bad entry id")?;
        match vault.get(&entry_id) {
            Ok(Some(entry)) => match entry.value {
                Value::Text(t) => Ok(t),
                _ => Err("entry has the wrong shape"),
            },
            Ok(None) => Err("entry missing"),
            Err(_) => Err("entry unreadable"),
        }
    };
    let host = Host::new(text(EntryKind::Host)?.expose_secret()).map_err(|_| "host invalid")?;
    let name = DisplayName::new(text(EntryKind::DisplayName)?.expose_secret())
        .map_err(|_| "name invalid")?;
    let credential = read_credential(vault, id)?;
    Ok(CameraSecrets {
        host,
        name,
        credential,
    })
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU16;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    use wardenlens_core::camera::{ModelRef, RtspPath, StreamSet};
    use wardenlens_core::events::EventSource;
    use wardenlens_core::time::UnixMs;
    use wardenlens_index::CameraRecord;
    use wardenlens_secrets::Credentials;
    use wardenlens_vault::Scan;

    use super::*;

    #[test]
    fn the_decoder_is_the_one_of_the_image_and_this_program_starts_it() {
        let decoder = decoder().unwrap();
        assert_eq!(
            decoder.program(),
            Path::new("/usr/local/libexec/wardenlens/ffmpeg")
        );
        let command = format!("{decoder:?}");
        let me = std::env::current_exe().unwrap();
        assert!(command.contains(me.to_str().unwrap()), "{command}");
    }

    /// A log writer the test reads back.
    #[derive(Clone, Default)]
    struct Capture(Arc<std::sync::Mutex<Vec<u8>>>);

    impl io::Write for Capture {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl tracing_subscriber::fmt::MakeWriter<'_> for Capture {
        type Writer = Self;
        fn make_writer(&self) -> Self {
            self.clone()
        }
    }

    pub(super) struct Site {
        _dir: tempfile::TempDir,
        pub(super) config: Config,
    }

    impl Site {
        pub(super) fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let t = dir.path().display().to_string();
            for d in ["state", "keys"] {
                let p = dir.path().join(d);
                std::fs::create_dir_all(&p).unwrap();
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
            let config = Config::from_toml_str(&format!(
                "[api]\nlisten = \"127.0.0.1:8080\"\n[storage]\nhot_root = \"{t}/hot\"\n\
                 archive_root = \"{t}/archive\"\n[database]\npath = \"{t}/state/index.db\"\n\
                 [secrets]\nkey_file = \"{t}/keys/secrets.key\"\n"
            ))
            .unwrap();
            KeyFile::generate(config.key_file()).unwrap();
            Self { _dir: dir, config }
        }

        fn key(&self) -> KeyFile {
            KeyFile::load(self.config.key_file()).unwrap()
        }

        /// What `serve` runs for the cameras of this site.
        fn camera_set(
            &self,
            fingerprint_key: Result<FingerprintKey, FingerprintKeyUnavailable>,
        ) -> CameraSet {
            let index = Index::open(self.config.database_path()).unwrap();
            let mono = InstantClock::new();
            camera_set(&self.config, &index, self.key(), mono, fingerprint_key).unwrap()
        }

        /// Registers `id` in the index and, per `parts`, writes its vault entries.
        fn add(&self, id: &str, host: bool, name: bool, login: Option<(&str, &str)>) {
            self.add_with_sub(id, host, name, login, None);
        }

        /// Sets the Basic opt-in of the registered camera `id`.
        fn allow_basic(&self, id: &str) {
            let catalogue = crate::commands::camera::catalogue().unwrap();
            let mut index = Index::open(self.config.database_path()).unwrap();
            let stored = index.list_cameras(&catalogue).unwrap();
            let record = stored
                .iter()
                .find(|s| s.record().id().as_str() == id)
                .unwrap()
                .record()
                .clone()
                .with_allow_basic_auth(true);
            index
                .upsert_camera(&record, &[], UnixMs::new(1_700_000_000_001).unwrap())
                .unwrap();
        }

        /// As `add`, with the registry's sub path of the camera.
        fn add_with_sub(
            &self,
            id: &str,
            host: bool,
            name: bool,
            login: Option<(&str, &str)>,
            sub: Option<&str>,
        ) {
            self.add_model(id, ("acme", "c1"), host, name, login, sub);
        }

        /// As `add_with_sub`, of the catalogue model `(vendor, model)`.
        pub(super) fn add_model(
            &self,
            id: &str,
            model: (&str, &str),
            host: bool,
            name: bool,
            login: Option<(&str, &str)>,
            sub: Option<&str>,
        ) {
            let id = CameraId::new(id).unwrap();
            let mut index = Index::open(self.config.database_path()).unwrap();
            let record = CameraRecord::new(
                id.clone(),
                ModelRef::new(model.0, model.1).unwrap(),
                NonZeroU16::new(554).unwrap(),
                StreamSet::new(
                    RtspPath::new("/s1").unwrap(),
                    sub.map(|p| RtspPath::new(p).unwrap()),
                ),
            );
            index
                .upsert_camera(&record, &[], UnixMs::new(1_700_000_000_000).unwrap())
                .unwrap();
            drop(index);
            let path = vault_path(&self.config);
            let mut vault = if path.exists() {
                Vault::open(&path, self.key()).unwrap()
            } else {
                Vault::create(&path, self.key()).unwrap()
            };
            let text = |s: &str| Value::Text(SecretString::from(s.to_owned()));
            if host {
                vault
                    .set(
                        &id.entry_id(EntryKind::Host).unwrap(),
                        EntryKind::Host,
                        &text("192.0.2.10"),
                        Scan::Normal,
                    )
                    .unwrap();
            }
            if name {
                vault
                    .set(
                        &id.entry_id(EntryKind::DisplayName).unwrap(),
                        EntryKind::DisplayName,
                        &text("Synthetic"),
                        Scan::Normal,
                    )
                    .unwrap();
            }
            if let Some((u, p)) = login {
                vault
                    .set(
                        &id.entry_id(EntryKind::Credential).unwrap(),
                        EntryKind::Credential,
                        &Value::Credential(Credentials::new(u, p)),
                        Scan::Normal,
                    )
                    .unwrap();
            }
        }
    }

    /// Acceptance (#315, #783, #784): one event source per camera whose catalogue model lists ONVIF,
    /// Baichuan or CGI events (ARCH-7: by the catalogue entry, never by camera id); a camera whose model
    /// lists none, or has no entry, gets none and is logged exactly once.
    #[test]
    fn a_camera_gets_the_event_source_its_model_lists_and_the_rest_log_once() {
        crate::test_support::consult_every_subscriber();
        let capture = Capture::default();
        let _guard = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_writer(capture.clone())
                .with_ansi(false)
                .finish(),
        );
        let site = Site::new();
        let login = Some(("u", "p"));
        // The same camera id never decides: the ids below say nothing about their models.
        for (id, model) in [
            ("tapo-1", ("tp-link", "tapo-c110")),
            ("tapo-2", ("tp-link", "tapo-c110")),
            ("dahua-1", ("dahua", "ipc-hfw4431r-z")),
            ("reolink-1", ("reolink", "rlc-520a")),
            ("rtt-1", ("rtt", "rtt-8700")),
            ("tapo-like", ("acme", "c1")),
        ] {
            site.add_model(id, model, true, true, login, None);
        }
        let set = site.camera_set(FingerprintKey::random());
        assert_eq!(set.cameras.len(), 6, "every camera records");
        let sourced: Vec<&str> = set
            .events
            .sources
            .iter()
            .map(|e| e.camera.as_str())
            .collect();
        assert_eq!(sourced, ["dahua-1", "reolink-1", "tapo-1", "tapo-2"]);
        // The camera the API shows carries the same decision (#780).
        let reported: Vec<(&str, Option<EventSource>)> = set
            .cameras
            .iter()
            .map(|c| (c.camera.id().as_str(), c.camera.event_source()))
            .collect();
        assert_eq!(
            reported,
            [
                ("dahua-1", Some(EventSource::Cgi)),
                ("reolink-1", Some(EventSource::Baichuan)),
                ("rtt-1", None),
                ("tapo-1", Some(EventSource::Onvif)),
                ("tapo-2", Some(EventSource::Onvif)),
                ("tapo-like", None),
            ]
        );
        for e in &set.events.sources {
            let built = match &e.source {
                ServeSource::Onvif(_) => EventSource::Onvif,
                ServeSource::Baichuan(_) => EventSource::Baichuan,
                ServeSource::Dahua(_) => EventSource::Cgi,
            };
            assert_eq!(e.channel, built, "{}", e.camera);
        }
        let text = String::from_utf8_lossy(&capture.0.lock().unwrap()).into_owned();
        for none in ["rtt-1", "tapo-like"] {
            let lines = text
                .lines()
                .filter(|l| l.contains("no event source") && l.contains(&format!("camera={none}")))
                .count();
            assert_eq!(lines, 1, "{none}: {text}");
        }
        for some in ["dahua-1", "reolink-1", "tapo-1", "tapo-2"] {
            let lines = text
                .lines()
                .filter(|l| l.contains("no event source") && l.contains(&format!("camera={some}")))
                .count();
            assert_eq!(
                lines, 0,
                "{some} has a source and is not logged as having none: {text}"
            );
        }
    }

    /// Without the key of the fingerprints the service still starts and every camera records; only
    /// the Baichuan and Dahua cameras have no event source, and the API says so.
    #[test]
    fn a_missing_fingerprint_key_costs_the_vendor_sources_only() {
        let log = crate::test_support::ThreadLog::start();
        let site = Site::new();
        let login = Some(("u", "p"));
        site.add_model("cam-a", ("reolink", "rlc-520a"), true, true, login, None);
        site.add_model("cam-b", ("tp-link", "tapo-c110"), true, true, login, None);
        let dahua = ("dahua", "ipc-hfw4431r-z");
        site.add_model("cam-c", dahua, true, true, login, None);
        let set = site.camera_set(Err(FingerprintKeyUnavailable));
        let reported: Vec<(&str, Option<EventSource>)> = set
            .cameras
            .iter()
            .map(|c| (c.camera.id().as_str(), c.camera.event_source()))
            .collect();
        assert_eq!(
            reported,
            [
                ("cam-a", None),
                ("cam-b", Some(EventSource::Onvif)),
                ("cam-c", None)
            ]
        );
        let sourced: Vec<&str> = set
            .events
            .sources
            .iter()
            .map(|e| e.camera.as_str())
            .collect();
        assert_eq!(sourced, ["cam-b"]);
        assert_eq!(log.matching(&["ERROR", "no random key"]).len(), 1);
        for camera in ["camera=cam-a", "camera=cam-c"] {
            let none = log.matching(&["WARN", "no event source", camera]);
            assert_eq!(none.len(), 1, "{camera}: {}", log.text());
        }
    }

    /// What is learned is kept under the registration of the listing that started the camera (#827).
    #[test]
    fn a_camera_brings_its_registration_from_the_listing() {
        let site = Site::new();
        site.add("cam-a", true, true, None);
        site.add("cam-b", true, true, None);
        let set = site.camera_set(FingerprintKey::random());
        let index = Index::open(site.config.database_path()).unwrap();
        let catalogue = crate::commands::camera::catalogue().unwrap();
        let listed = index.list_cameras(&catalogue).unwrap();
        assert_eq!((set.cameras.len(), listed.len()), (2, 2));
        for (input, stored) in set.cameras.iter().zip(&listed) {
            assert_eq!(input.registration, Some(stored.registration()));
        }
    }

    #[test]
    fn a_camera_with_host_name_and_login_is_read() {
        let site = Site::new();
        site.add("cam-a", true, true, Some(("svc-user", "synthetic-pass-1")));
        let index = Index::open(site.config.database_path()).unwrap();
        let inputs = camera_inputs(&site.config, &index, site.key()).unwrap();
        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0].camera.id().as_str(), "cam-a");
        assert_eq!(inputs[0].camera.port().get(), 554);
    }

    /// A registered sub path gives the camera a sub source (same vault entries, so the same login); a camera
    /// without one has none, and the camera shown to the API carries the registry's stream set. The sub
    /// source opens the sub path as `StreamRole::Sub` on the camera's host and port with the main stream's
    /// Basic opt-in, whichever way it is set.
    #[test]
    fn a_registered_sub_path_gives_the_camera_a_sub_source() {
        use wardenlens_core::camera::StreamRole;
        for basic in [false, true] {
            let site = Site::new();
            site.add_with_sub("cam-a", true, true, Some(("u", "p")), Some("/s2"));
            site.add("cam-b", true, true, Some(("u", "p")));
            if basic {
                site.allow_basic("cam-a");
            }
            let index = Index::open(site.config.database_path()).unwrap();
            let inputs = camera_inputs(&site.config, &index, site.key()).unwrap();
            let has_sub: Vec<(&str, bool)> = inputs
                .iter()
                .map(|i| (i.camera.id().as_str(), i.sub.is_some()))
                .collect();
            assert_eq!(has_sub, [("cam-a", true), ("cam-b", false)]);
            let a = &inputs[0];
            let sub = a.sub.as_ref().unwrap();
            assert_eq!(
                a.camera.streams().sub.as_ref().map(RtspPath::as_str),
                Some("/s2")
            );
            assert_eq!(a.source.role(), StreamRole::Main);
            assert_eq!(a.source.path().as_str(), "/s1");
            assert_eq!(sub.role(), StreamRole::Sub);
            assert_eq!(sub.path().as_str(), "/s2");
            assert_eq!(sub.open_options(), a.source.open_options());
            assert_eq!(
                sub.open_options().allow_basic_auth,
                basic,
                "basic = {basic}"
            );
        }
    }

    /// Adversary #302: a registry whose sub path equals the main path (two ONVIF profiles on one encoder) must
    /// not open a second, identical main-resolution session on the camera and call it the sub stream.
    #[test]
    fn adv_302_a_sub_path_equal_to_the_main_path_opens_no_second_session() {
        let site = Site::new();
        site.add_with_sub("cam-a", true, true, Some(("u", "p")), Some("/s1"));
        let index = Index::open(site.config.database_path()).unwrap();
        let inputs = camera_inputs(&site.config, &index, site.key()).unwrap();
        assert_eq!(inputs.len(), 1);
        assert!(
            inputs[0].sub.is_none(),
            "sub path == main path: a duplicate session of the main stream"
        );
        assert!(
            inputs[0].camera.streams().sub.is_none(),
            "the API must not offer a sub stream that is the main one"
        );
    }

    /// One camera with a missing entry is skipped; the others are kept. A camera without a login
    /// entry is anonymous, not an error.
    #[test]
    fn an_incomplete_camera_is_skipped_and_the_others_run() {
        let site = Site::new();
        site.add("cam-a", true, true, None);
        site.add("cam-nohost", false, true, Some(("u", "p")));
        site.add("cam-noname", true, false, None);
        site.add("cam-b", true, true, Some(("u", "p")));
        let index = Index::open(site.config.database_path()).unwrap();
        let inputs = camera_inputs(&site.config, &index, site.key()).unwrap();
        let ids: Vec<&str> = inputs.iter().map(|i| i.camera.id().as_str()).collect();
        assert_eq!(ids, ["cam-a", "cam-b"]);
    }

    #[test]
    fn an_empty_registry_needs_no_vault() {
        let site = Site::new();
        let index = Index::open(site.config.database_path()).unwrap();
        assert!(!vault_path(&site.config).exists());
        let inputs = camera_inputs(&site.config, &index, site.key()).unwrap();
        assert!(inputs.is_empty());
    }

    /// With cameras registered, a vault that does not exist is a refusal (exit 2), not a service
    /// that silently records nothing.
    #[test]
    fn registered_cameras_without_a_vault_refuse_to_start() {
        let site = Site::new();
        site.add("cam-a", true, true, None);
        std::fs::remove_file(vault_path(&site.config)).unwrap();
        let index = Index::open(site.config.database_path()).unwrap();
        let err = camera_inputs(&site.config, &index, site.key())
            .err()
            .unwrap();
        assert!(matches!(err, CommandError::Vault(_)));
        assert_eq!(err.exit_code(), 2);
    }

    fn runtime_with_a_stuck_blocking_task() -> tokio::runtime::Runtime {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_secs(30)));
            tokio::time::sleep(Duration::from_millis(50)).await;
        });
        runtime
    }

    /// The real tail of `start`: an overrun is exit 1 and returns at once (not after the stuck
    /// task); a refusal and an abandoned start-up do not wait either; a clean stop waits at most
    /// the short grace. Passing `clean = true` for the overrun would take the grace and fail the
    /// 500 ms bound.
    #[test]
    fn the_tail_of_start_never_waits_for_blocking_tasks() {
        let bounds = [
            (
                Err(CommandError::Serve(ServeError::ShutdownTimeout(
                    Duration::from_secs(10),
                ))),
                Some(1),
                500,
            ),
            (Err(CommandError::AlreadyRunning), Some(2), 500),
            (Ok(Stopped::Abandoned), None, 500),
            (Ok(Stopped::Clean), None, 3000),
        ];
        for (result, code, bound_ms) in bounds {
            let at = std::time::Instant::now();
            let out = finish(
                runtime_with_a_stuck_blocking_task(),
                result,
                Some(Instant::now()),
                Duration::from_secs(10),
            );
            assert!(
                at.elapsed() < Duration::from_millis(bound_ms) + Duration::from_millis(100),
                "{:?}",
                at.elapsed()
            );
            match (out, code) {
                (Ok(()), None) => {}
                (Err(e), Some(c)) => assert_eq!(e.exit_code(), c),
                (other, _) => panic!("unexpected {other:?}"),
            }
        }
    }

    /// The grace comes out of the remaining deadline: with explicit instants (no timers), the
    /// budget is the full grace early on, what is left near the end, and nothing past it.
    #[test]
    fn the_clean_grace_is_taken_out_of_the_remaining_deadline() {
        let t0 = Instant::now();
        let limit = Duration::from_secs(10);
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let table = [
            (0, Duration::from_secs(1)),
            (8_999, Duration::from_secs(1)),
            (9_000, Duration::from_secs(1)),
            (9_400, Duration::from_millis(600)),
            (9_999, Duration::from_millis(1)),
            (10_000, Duration::ZERO),
            (12_000, Duration::ZERO),
        ];
        for (now_ms, want) in table {
            assert_eq!(
                clean_budget(t0, limit, at(now_ms)),
                want,
                "now = {now_ms} ms"
            );
        }
    }

    /// A clean stop that used most of the deadline releases within what is left of it, although a
    /// blocking task is stuck: signalled 1.9 s ago of 2 s, so about 100 ms remain (the full grace
    /// would take 1 s, as before this was taken out of the budget).
    #[test]
    fn a_late_clean_stop_releases_within_the_remaining_deadline() {
        let limit = Duration::from_secs(2);
        let signalled = Instant::now()
            .checked_sub(Duration::from_millis(1900))
            .unwrap();
        let at = Instant::now();
        finish(
            runtime_with_a_stuck_blocking_task(),
            Ok(Stopped::Clean),
            Some(signalled),
            limit,
        )
        .unwrap();
        // The runtime was built (and a 50 ms warm-up run) inside the measured span as well.
        assert!(
            at.elapsed() < Duration::from_millis(700),
            "{:?}",
            at.elapsed()
        );
    }

    #[test]
    fn exit_codes() {
        assert_eq!(CommandError::AlreadyRunning.exit_code(), 2);
        assert_eq!(
            CommandError::Serve(ServeError::ShutdownTimeout(Duration::from_secs(10))).exit_code(),
            1
        );
        let invalid =
            ConfigFileError::Invalid(wardenlens_core::config::ConfigError::Missing { key: "k" });
        assert_eq!(CommandError::Config(invalid).exit_code(), 1);
    }

    /// #601 adversary: the stop that left the index held is an overrun (exit 1, like
    /// `ShutdownTimeout`), not a refusal (2), and the runtime is released without waiting.
    #[test]
    fn an_index_busy_at_shutdown_exits_1() {
        assert_eq!(
            CommandError::Serve(ServeError::IndexBusyAtShutdown).exit_code(),
            1
        );
    }

    #[test]
    fn a_second_lock_on_the_same_site_is_refused_until_the_first_is_dropped() {
        let site = Site::new();
        let first = take_process_lock(&site.config).unwrap();
        let err = take_process_lock(&site.config).err().unwrap();
        assert!(matches!(err, CommandError::AlreadyRunning));
        drop(first);
        take_process_lock(&site.config).unwrap();
    }
}
