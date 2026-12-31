//! Helpers shared by tests that capture log output (test builds only).

/// Makes a scoped subscriber (`set_default`, `with_default`) safe to read back when other test
/// threads log in parallel (#601).
///
/// `tracing` caches, per call site, whether any subscriber wants it. While **one** dispatcher
/// exists in the process it computes that from the *registering thread's own* default, so a
/// parallel test that reaches a call site first (with no subscriber on its thread) caches "never"
/// for everyone, and the capturing test then misses a line. From the second dispatcher on, every
/// registration asks all of them. Two dispatchers are therefore kept alive for the whole process,
/// made before a test installs its own.
pub(crate) fn consult_every_subscriber() {
    static KEEP: std::sync::OnceLock<[tracing::Dispatch; 2]> = std::sync::OnceLock::new();
    KEEP.get_or_init(|| {
        [
            tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default()),
            tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default()),
        ]
    });
}

/// [`tracing::subscriber::with_default`] after [`consult_every_subscriber`].
pub(crate) fn with_default<S, T>(subscriber: S, f: impl FnOnce() -> T) -> T
where
    S: tracing::Subscriber + Send + Sync + 'static,
{
    consult_every_subscriber();
    tracing::subscriber::with_default(subscriber, f)
}

pub(crate) mod baichuan_peer;
pub(crate) mod cgi_peer;

/// How long [`guarded`] waits: a hang guard (TEST-5 (a)), far above any run.
const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(60);

/// Runs `test` on a current-thread runtime on a thread of its own, with tokio's clock paused from
/// the start if `paused`, and fails instead of hanging: a tokio timeout cannot guard a test that
/// moves tokio's clock.
pub(crate) fn guarded<F>(paused: bool, test: impl FnOnce() -> F + Send + 'static)
where
    F: std::future::Future<Output = ()>,
{
    guarded_for(HANG_GUARD, paused, test);
}

/// [`guarded`] with a limit of its own, for a test whose slowest run is more than a tenth of the usual one.
pub(crate) fn guarded_for<F>(
    limit: std::time::Duration,
    paused: bool,
    test: impl FnOnce() -> F + Send + 'static,
) where
    F: std::future::Future<Output = ()>,
{
    let (done, outcome) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let run = std::panic::AssertUnwindSafe(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .start_paused(paused)
                .build()
                .unwrap()
                .block_on(test());
        });
        let _ = done.send(std::panic::catch_unwind(run));
    });
    match outcome.recv_timeout(limit) {
        Ok(Ok(())) => {}
        Ok(Err(panic)) => std::panic::resume_unwind(panic),
        Err(e) => panic!("the test did not finish in {limit:?}: {e}"),
    }
}

/// Everything logged on this thread, at every level, while the guard lives. Tests on a
/// current-thread runtime see the lines of every task.
pub(crate) struct ThreadLog {
    lines: LogLines,
    _guard: tracing::subscriber::DefaultGuard,
}

#[derive(Clone, Default)]
struct LogLines(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for LogLines {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if let Ok(mut lines) = self.0.lock() {
            lines.extend_from_slice(bytes);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl tracing_subscriber::fmt::MakeWriter<'_> for LogLines {
    type Writer = Self;

    fn make_writer(&self) -> Self {
        self.clone()
    }
}

impl ThreadLog {
    pub(crate) fn start() -> Self {
        consult_every_subscriber();
        let lines = LogLines::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(lines.clone())
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .finish();
        Self {
            lines,
            _guard: tracing::subscriber::set_default(subscriber),
        }
    }

    pub(crate) fn text(&self) -> String {
        let bytes = self.lines.0.lock().map_or_default(|l| l.clone());
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// The lines that contain every one of `needles`; each line ends with a space, so that a
    /// needle can end a field with one.
    pub(crate) fn matching(&self, needles: &[&str]) -> Vec<String> {
        self.text()
            .lines()
            .map(|l| format!("{l} "))
            .filter(|l| needles.iter().all(|n| l.contains(n)))
            .collect()
    }
}

pub(crate) mod held_lookup;
