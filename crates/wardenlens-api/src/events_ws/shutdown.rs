//! The service's stop signal as the event sockets see it (ADR 0007 section 9 "Plumbing" item 4):
//! `GracefulShutdown::watch` does not see an upgraded socket, so each socket's task selects on
//! this signal and closes with `1001`.

use tokio::sync::watch;

/// The composition root's half: [`ShutdownTrigger::fire`] tells every socket to close.
#[derive(Debug)]
pub struct ShutdownTrigger(watch::Sender<bool>);

/// A socket's view of the stop request; cheap to clone.
#[derive(Debug, Clone)]
pub struct ShutdownSignal(watch::Receiver<bool>);

/// A trigger and its signal.
#[must_use]
pub fn shutdown_channel() -> (ShutdownTrigger, ShutdownSignal) {
    let (tx, rx) = watch::channel(false);
    (ShutdownTrigger(tx), ShutdownSignal(rx))
}

impl ShutdownTrigger {
    /// Asks every socket to close. Idempotent; it never blocks.
    pub fn fire(&self) {
        self.0.send_replace(true);
    }
}

impl ShutdownSignal {
    /// A signal that never fires: for a router with no service stop to follow.
    #[must_use]
    pub fn never() -> Self {
        // The sender is dropped at once: `fired` then stays pending for ever.
        Self(watch::channel(false).1)
    }

    /// Resolves once [`ShutdownTrigger::fire`] was called (sticky). Pending for ever when the
    /// trigger is gone without having fired.
    pub async fn fired(&mut self) {
        loop {
            if *self.0.borrow_and_update() {
                return;
            }
            if self.0.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }
}
