//! A blocking credential lookup that the test holds, as another process would hold the vault.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};

use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wardenlens_core::camera::{CameraId, Credential};

use crate::wiring::BlockingLookup;

/// Tells that it has begun, waits for the test, then asks `inner`.
pub(crate) struct Held<L> {
    inner: L,
    begun: tokio::sync::mpsc::UnboundedSender<()>,
    release: Mutex<mpsc::Receiver<()>>,
    running: AtomicUsize,
    most: Arc<AtomicUsize>,
}

/// The test's side. Dropping it releases every lookup.
pub(crate) struct Holder {
    /// One message per lookup that has begun.
    pub(crate) begun: UnboundedReceiver<()>,
    /// One message lets one lookup go on.
    pub(crate) release: mpsc::Sender<()>,
    /// The most lookups that ran at the same time.
    pub(crate) most: Arc<AtomicUsize>,
}

pub(crate) fn held<L: BlockingLookup>(inner: L) -> (Held<L>, Holder) {
    let (begun, has_begun) = unbounded_channel();
    let (release, released) = mpsc::channel();
    let most = Arc::default();
    let held = Held {
        inner,
        begun,
        release: Mutex::new(released),
        running: AtomicUsize::new(0),
        most: Arc::clone(&most),
    };
    let holder = Holder {
        begun: has_begun,
        release,
        most,
    };
    (held, holder)
}

impl<L: BlockingLookup> BlockingLookup for Held<L> {
    type Error = L::Error;

    fn lookup(&self, camera: &CameraId) -> Result<Option<Credential>, L::Error> {
        let running = self
            .running
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1);
        self.most.fetch_max(running, Ordering::SeqCst);
        // Both fail only when the test has ended.
        let _ = self.begun.send(());
        let _ = self
            .release
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .recv();
        let answer = self.inner.lookup(camera);
        self.running.fetch_sub(1, Ordering::SeqCst);
        answer
    }
}
