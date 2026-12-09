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
