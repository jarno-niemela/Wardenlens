//! The requests the page still has in flight (ADR 0011 section 5 item 6), kept on the Rust side.
//!
//! **A set keyed by `requestId`, not a counter.** `Network.requestWillBeSent` inserts the id; a redirect repeats
//! the event with the **same** id (and a `redirectResponse`), so a counter would count it twice (M18 saw `/r` to
//! `/final` give two events for one id); `Network.loadingFinished` and `Network.loadingFailed` remove it. The key
//! also carries the session, because a request id is only unique within what one target reports, and a target
//! that detaches takes its requests with it (a request of a closed popup would otherwise stay for ever).
//!
//! **Long-lived requests are excluded**, because they never finish: by URL **path** (the query is ignored) and by
//! resource type. [`EXCLUDED_PATHS`] and [`EXCLUDED_TYPES`] are the one list; a new streaming route adds itself
//! to it in the same change (M18: an `EventSource` and a streaming `fetch` both stayed in the set for ever).

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use crate::report::peer_text;

/// Resource types that never finish. Exact, case-sensitive (Chrome's spelling).
pub(crate) const EXCLUDED_TYPES: [&str; 3] = ["EventSource", "WebSocket", "Media"];

/// A path segment of an excluded route: a literal, or the one-segment camera id.
#[derive(Debug, Clone, Copy)]
enum Seg {
    Lit(&'static str),
    Id,
}

/// The routes that stream (ADR 0007, ADR 0008 section 6): the HTTP live stream, its WebSocket, the event
/// WebSocket and the general one. Each is the segments after the leading `/`.
const EXCLUDED_PATHS: [&[Seg]; 4] = [
    &[
        Seg::Lit("api"),
        Seg::Lit("v1"),
        Seg::Lit("cameras"),
        Seg::Id,
        Seg::Lit("live"),
    ],
    &[
        Seg::Lit("api"),
        Seg::Lit("v1"),
        Seg::Lit("cameras"),
        Seg::Id,
        Seg::Lit("live"),
        Seg::Lit("ws"),
    ],
    &[
        Seg::Lit("api"),
        Seg::Lit("v1"),
        Seg::Lit("events"),
        Seg::Lit("ws"),
    ],
    &[Seg::Lit("api"), Seg::Lit("v1"), Seg::Lit("ws")],
];

/// The path of an absolute URL, without its query and fragment: `""` for a URL with no path. A text that has
/// no `scheme://` is taken to be a path already.
pub(crate) fn url_path(url: &str) -> &str {
    // Neither the authority nor the scheme can contain `?` or `#`, so cutting first is unambiguous.
    let end = url.find(['?', '#']).unwrap_or(url.len());
    let url = url.get(..end).unwrap_or(url);
    let Some((scheme, rest)) = url.split_once("://") else {
        return url;
    };
    let is_scheme = !scheme.is_empty()
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
    if !is_scheme {
        return url;
    }
    rest.find('/').and_then(|at| rest.get(at..)).unwrap_or("")
}

/// Whether a request for `url` of resource type `kind` is long-lived and so never counted.
pub(crate) fn is_excluded(url: &str, kind: &str) -> bool {
    if EXCLUDED_TYPES.contains(&kind) {
        return true;
    }
    let Some(path) = url_path(url).strip_prefix('/') else {
        return false;
    };
    let parts: Vec<&str> = path.split('/').collect();
    EXCLUDED_PATHS.iter().any(|pattern| {
        pattern.len() == parts.len()
            && pattern.iter().zip(&parts).all(|(want, got)| match want {
                Seg::Lit(lit) => lit == got,
                Seg::Id => !got.is_empty(),
            })
    })
}

/// The most requests tracked at once. A page can start requests without limit; past this the extra ones are only
/// counted ([`InFlight::summary`] says so) and the set stays non-empty until as many ends have arrived.
pub(crate) const MAX_OPEN: usize = 10_000;

/// The most entries a failure message lists.
pub(crate) const LISTED: usize = 20;

#[derive(Debug, Default)]
struct State {
    /// Requests past [`MAX_OPEN`] that were not tracked and have not ended.
    overflow: u64,
    /// `(session, requestId)` to the URL, cut and escaped for a failure message.
    open: BTreeMap<(String, String), String>,
    /// How many ids were ever inserted (a repeat of a redirect counts once).
    inserted: u64,
}

/// The in-flight set of one browser.
#[derive(Debug, Default)]
pub(crate) struct InFlight {
    state: Mutex<State>,
}

impl InFlight {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `Network.requestWillBeSent`: an id that is not excluded is inserted (a repeat for a redirect keeps one
    /// entry, with the newest URL); a repeat whose new URL **is** excluded (a redirect to a stream) removes it.
    pub(crate) fn will_be_sent(&self, session: &str, id: &str, url: &str, kind: &str) {
        let key = (session.to_owned(), id.to_owned());
        let mut s = self.lock();
        if is_excluded(url, kind) {
            s.open.remove(&key);
        } else if let Some(known) = s.open.get_mut(&key) {
            *known = peer_text(url);
        } else if s.open.len() >= MAX_OPEN {
            s.overflow = s.overflow.saturating_add(1);
        } else {
            s.open.insert(key, peer_text(url));
            s.inserted = s.inserted.saturating_add(1);
        }
    }

    /// `Network.loadingFinished` and `Network.loadingFailed`.
    pub(crate) fn ended(&self, session: &str, id: &str) {
        let mut s = self.lock();
        if s.open
            .remove(&(session.to_owned(), id.to_owned()))
            .is_none()
        {
            // An id that was not tracked may be one past the cap.
            s.overflow = s.overflow.saturating_sub(1);
        }
    }

    /// A target went away: its requests are not coming back.
    pub(crate) fn forget_session(&self, session: &str) {
        self.lock().open.retain(|(s, _), _| s != session);
    }

    /// Nothing is in flight.
    pub(crate) fn is_empty(&self) -> bool {
        let s = self.lock();
        s.open.is_empty() && s.overflow == 0
    }

    /// What a failure message says: the first [`LISTED`] URLs, then "and N more", then the count of requests past
    /// [`MAX_OPEN`]. Empty when nothing is in flight.
    pub(crate) fn summary(&self) -> Vec<String> {
        let s = self.lock();
        let mut out: Vec<String> = s.open.values().take(LISTED).cloned().collect();
        if s.open.len() > LISTED {
            out.push(format!("and {} more", s.open.len().saturating_sub(LISTED)));
        }
        if s.overflow > 0 {
            out.push(format!(
                "and {} more that were not tracked (over {MAX_OPEN})",
                s.overflow
            ));
        }
        out
    }

    /// The URLs still in flight, for the failure message of a wait.
    pub(crate) fn listed(&self) -> Vec<String> {
        self.lock().open.values().cloned().collect()
    }

    /// How many requests were ever counted (a diagnostic: it shows that the events arrive).
    pub(crate) fn inserted(&self) -> u64 {
        self.lock().inserted
    }
}

#[cfg(test)]
#[path = "inflight_tests.rs"]
mod tests;
