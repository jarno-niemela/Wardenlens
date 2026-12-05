//! The state the no-network layers of one browser share (ADR 0011 section 3): the test origin's port, the
//! registered ICE ports and the log of what was seen. There is no switch that turns a layer off; a test
//! can only say which port is its own and which entries it expects.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use crate::report::Report;

/// The ICE ports of harness-owned listeners that the WebRTC wrapper allows (`World::allow_ice_port`).
/// **Empty by default**: a TURN or STUN port of another local service, such as the NVR's own port, is
/// refused. Cheap to clone; every clone is the same set.
#[derive(Debug, Clone, Default)]
pub struct IcePorts(Arc<Mutex<BTreeSet<u16>>>);

impl IcePorts {
    /// A new, empty allow-list.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers the port of a listener the harness owns. Takes effect for documents created after the
    /// call (the wrapper is built when a target is attached).
    pub fn allow(&self, port: u16) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(port);
    }

    /// The registered ports.
    #[must_use]
    pub fn snapshot(&self) -> BTreeSet<u16> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[derive(Debug, Default)]
struct Inner {
    /// The port of the test's own origin, `http://127.0.0.1:<port>`; 0 until the test sets it.
    port: AtomicU16,
    ice: IcePorts,
    report: Report,
    /// The sessions of refused targets (popups): the end-of-test check round-trips each of them too.
    refused: std::sync::Mutex<Vec<String>>,
    /// Why a refused target could not be held inert (a worker whose layers cannot be enabled and that
    /// cannot be closed): Chrome is killed the moment one is listed (ADR 0011 M40).
    uninert: std::sync::Mutex<Vec<String>>,
    /// The page's clock: the instant the pages see, and the targets that follow it (ADR 0011 section 4).
    clock: crate::clock::PageClock,
    /// Ends Chrome (SIGKILL of its process group); set by the browser after launch.
    killer: std::sync::Mutex<KillHandle>,
    /// The requests the page has in flight (ADR 0011 section 5 item 6).
    in_flight: crate::inflight::InFlight,
    /// The width and theme the page was last put at, `None` before the first and while a change is half done.
    view: std::sync::Mutex<Option<(u32, crate::waits::Theme)>>,
}

/// The way to end Chrome, with a `Debug` of its own (a closure has none).
#[derive(Default)]
struct KillHandle(Option<Arc<dyn Fn() + Send + Sync>>);

impl std::fmt::Debug for KillHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() {
            "KillHandle(set)"
        } else {
            "KillHandle(none)"
        })
    }
}

/// The shared state of the layers of one browser. Cheap to clone.
#[derive(Debug, Clone, Default)]
pub struct Layers {
    inner: Arc<Inner>,
}

impl Layers {
    /// A new state: no origin port (so no request is the test's own yet), no ICE port, an empty log.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A new state whose ICE allow-list is `ports` (the list of a [`World`](crate::World)): the wrapper of
    /// every target attached afterwards, **the adopted page included**, is built from it, so ports must be
    /// registered before the browser is launched.
    #[must_use]
    pub fn with_ice_ports(ports: IcePorts) -> Self {
        Self {
            inner: Arc::new(Inner {
                ice: ports,
                ..Inner::default()
            }),
        }
    }

    /// Names the port of the origin the test's pages are served from; `http://127.0.0.1:<port>` and
    /// `ws://127.0.0.1:<port>` are then the only network the page may use. Call before navigating.
    pub fn allow_origin_port(&self, port: u16) {
        self.inner.port.store(port, Ordering::SeqCst);
    }

    /// The test origin's port, 0 when none was set.
    #[must_use]
    pub fn origin_port(&self) -> u16 {
        self.inner.port.load(Ordering::SeqCst)
    }

    /// The page clock, which every allowed target's clock script follows.
    pub(crate) fn page_clock(&self) -> &crate::clock::PageClock {
        &self.inner.clock
    }

    /// The requests in flight, as the page's `Network` events report them.
    pub(crate) fn in_flight(&self) -> &crate::inflight::InFlight {
        &self.inner.in_flight
    }

    /// The URLs of the requests the page has in flight now (ADR 0011 section 5 item 6): what a wait that does not
    /// settle lists. Long-lived requests (streams, `WebSocket`s, `EventSource`) are never in it.
    #[must_use]
    pub fn requests_in_flight(&self) -> Vec<String> {
        self.inner.in_flight.listed()
    }

    /// How many requests were ever counted in flight, a repeat of a redirect once: a diagnostic that shows
    /// the `Network` events reach the harness.
    #[must_use]
    pub fn requests_counted(&self) -> u64 {
        self.inner.in_flight.inserted()
    }

    /// The width and theme last applied, `None` when none was or a change did not finish.
    pub(crate) fn view(&self) -> Option<(u32, crate::waits::Theme)> {
        *self
            .inner
            .view
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Records the width and theme the page is at (`None` before a change starts).
    pub(crate) fn set_view(&self, view: Option<(u32, crate::waits::Theme)>) {
        *self
            .inner
            .view
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = view;
    }

    /// The registered ICE ports.
    #[must_use]
    pub fn ice_ports(&self) -> &IcePorts {
        &self.inner.ice
    }

    /// Remembers the session of a refused target, for the end-of-test round trip.
    pub(crate) fn note_refused_session(&self, session: &str) {
        self.inner
            .refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(session.to_owned());
    }

    /// Records that a refused target could not be held inert, **and kills Chrome at once**: a paused target
    /// that cannot be failed closed is released by anything (a navigation, a detach), so nothing may be
    /// allowed to happen after this (M40). The caller records its violation first.
    pub(crate) fn note_uninert(&self, why: &str) {
        self.inner
            .uninert
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(why.to_owned());
        self.kill_now();
    }

    /// Gives the layers the way to end Chrome.
    pub(crate) fn set_killer(&self, kill: Arc<dyn Fn() + Send + Sync>) {
        self.inner
            .killer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .0 = Some(kill);
    }

    /// Ends Chrome now, if a killer was set (a state made without a browser, in a unit test, has none).
    pub(crate) fn kill_now(&self) {
        let kill = self
            .inner
            .killer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .0
            .clone();
        if let Some(kill) = kill {
            kill();
        }
    }

    /// Why a refused target could not be held inert; empty when all are.
    pub(crate) fn uninert(&self) -> Vec<String> {
        self.inner
            .uninert
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The sessions of the refused targets so far.
    pub(crate) fn refused_sessions(&self) -> Vec<String> {
        self.inner
            .refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The log of what the layers saw.
    #[must_use]
    pub fn report(&self) -> &Report {
        &self.inner.report
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_state_has_no_origin_no_ice_port_and_an_empty_log() {
        let l = Layers::new();
        assert_eq!(l.origin_port(), 0);
        assert!(l.ice_ports().snapshot().is_empty());
        assert!(l.report().entries().is_empty());
    }

    #[test]
    fn clones_share_the_port_the_ice_ports_and_the_log() {
        let a = Layers::new();
        let b = a.clone();
        b.allow_origin_port(4242);
        b.ice_ports().allow(3478);
        b.ice_ports().allow(3478);
        assert_eq!(a.origin_port(), 4242);
        assert_eq!(
            a.ice_ports().snapshot().into_iter().collect::<Vec<_>>(),
            [3478]
        );
        assert!(std::ptr::eq(a.report(), a.report()));
        b.report()
            .add(crate::Violation::WindowOpen { url: "u".into() });
        assert_eq!(a.report().entries().len(), 1);
    }

    #[test]
    fn a_state_made_with_an_ice_list_shares_that_list_and_nothing_else() {
        let list = IcePorts::new();
        list.allow(7);
        let l = Layers::with_ice_ports(list.clone());
        assert_eq!(
            l.ice_ports().snapshot().into_iter().collect::<Vec<_>>(),
            [7]
        );
        assert_eq!(l.origin_port(), 0);
        assert!(l.report().entries().is_empty());
        list.allow(8);
        assert_eq!(l.ice_ports().snapshot().len(), 2, "one list, not a copy");
    }

    #[test]
    fn the_inertness_list_starts_empty_is_shared_by_clones_and_listing_kills_once_a_killer_is_set()
    {
        let a = Layers::new();
        assert!(a.uninert().is_empty());
        let b = a.clone();
        // No killer yet: listing records and kills nothing.
        b.note_uninert("worker W0");
        let kills = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let k = kills.clone();
        a.set_killer(Arc::new(move || {
            k.fetch_add(1, Ordering::SeqCst);
        }));
        b.note_uninert("worker W1");
        assert_eq!(a.uninert(), ["worker W0", "worker W1"]);
        assert_eq!(kills.load(Ordering::SeqCst), 1);
        a.kill_now();
        assert_eq!(kills.load(Ordering::SeqCst), 2);
        assert!(Layers::new().uninert().is_empty());
    }

    #[test]
    fn two_states_share_nothing() {
        let a = Layers::new();
        let b = Layers::new();
        a.allow_origin_port(1);
        a.ice_ports().allow(2);
        assert_eq!(b.origin_port(), 0);
        assert!(b.ice_ports().snapshot().is_empty());
    }
}
