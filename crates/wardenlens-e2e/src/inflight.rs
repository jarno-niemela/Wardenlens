//! The requests the page still has in flight (ADR 0011 section 5 item 6), kept on the Rust side.
//!
//! **A set keyed by `requestId`, not a counter.** `Network.requestWillBeSent` inserts the id; a redirect repeats
//! the event with the **same** id (and a `redirectResponse`), so a counter would count it twice (M18 saw `/r` to
//! `/final` give two events for one id); `Network.loadingFinished` and `Network.loadingFailed` remove it. The key
//! also carries the session, because a request id is only unique within what one target reports, and a target
//! that detaches takes its requests with it (a request of a closed popup would otherwise stay for ever).
//!
//! **A document that is replaced takes its requests with it too.** Chrome does not say how a request ended that was still
//! open when its document went away: neither `loadingFinished` nor `loadingFailed` comes, although the server has answered
//! (#908). So [`InFlight::navigated`] drops them when the next document is there.
//!
//! **The load of a page that another one overtook goes then too** (#931): the request for a document that was already shown,
//! or that was sent before the request for the one that is shown now. It does not go as soon as the later request is sent:
//! a download, a 204 or an abort shows nothing, and the older page goes on loading.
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

/// A request that has not ended.
#[derive(Debug, Default)]
struct Open {
    /// Cut and escaped for a failure message.
    url: String,
    frame: String,
    /// The document that sent it. The request for a document itself has the id of its own loader here.
    loader: String,
    /// Its place among all requests; a redirect keeps it.
    order: u64,
    /// The request for a document that its frame has shown.
    is_shown: bool,
}

#[derive(Debug, Default)]
struct State {
    /// Sessions that went past [`MAX_OPEN`], with how many requests were not tracked. **Sticky**: an end of a
    /// request that is not in the set says nothing about one that was never put in it, so the entry stays (and
    /// the set stays non-empty) until the session detaches.
    overflow: BTreeMap<String, u64>,
    /// By `(session, requestId)`.
    open: BTreeMap<(String, String), Open>,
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
            known.url = peer_text(url);
        } else if s.open.len() >= MAX_OPEN {
            let n = s.overflow.entry(session.to_owned()).or_insert(0);
            *n = n.saturating_add(1);
        } else {
            s.inserted = s.inserted.saturating_add(1);
            let request = Open {
                url: peer_text(url),
                order: s.inserted,
                ..Open::default()
            };
            s.open.insert(key, request);
        }
    }

    /// Notes the frame and the document (`loaderId`) that sent an open request.
    pub(crate) fn sent_by(&self, session: &str, id: &str, frame: &str, loader: &str) {
        let key = (session.to_owned(), id.to_owned());
        if let Some(request) = self.lock().open.get_mut(&key) {
            frame.clone_into(&mut request.frame);
            loader.clone_into(&mut request.loader);
        }
    }

    /// `Page.frameNavigated`: `frame` shows the document `loader` now, and what the one before it had open is over. With the
    /// top frame every frame inside it went away. A request for a document that `frame` is to show later stays: one that
    /// was not shown yet and was sent after the request for `loader`, when that one is still known.
    pub(crate) fn navigated(&self, session: &str, frame: &str, loader: &str, is_top: bool) {
        let mut s = self.lock();
        let shown = s.open.get_mut(&(session.to_owned(), loader.to_owned()));
        let shown_order = shown.map_or(0, |request| {
            request.is_shown = true;
            request.order
        });
        s.open.retain(|(owner, id), request| {
            let is_inside = owner == session && (is_top || request.frame == frame);
            let is_next = request.frame == frame
                && request.loader == *id
                && !request.is_shown
                && request.order > shown_order;
            !is_inside || request.loader == loader || is_next
        });
    }

    /// `Network.loadingFinished` and `Network.loadingFailed`. Never touches the overflow.
    pub(crate) fn ended(&self, session: &str, id: &str) {
        self.lock()
            .open
            .remove(&(session.to_owned(), id.to_owned()));
    }

    /// A target went away: its requests are not coming back, those past the bound included.
    pub(crate) fn forget_session(&self, session: &str) {
        let mut s = self.lock();
        s.open.retain(|(owner, _), _| owner != session);
        s.overflow.remove(session);
    }

    /// Nothing is in flight.
    pub(crate) fn is_empty(&self) -> bool {
        let s = self.lock();
        s.open.is_empty() && s.overflow.is_empty()
    }

    /// What a failure message says: the first [`LISTED`] URLs, then "and N more", then the count of requests past
    /// [`MAX_OPEN`]. Empty when nothing is in flight.
    pub(crate) fn summary(&self) -> Vec<String> {
        let s = self.lock();
        let mut out: Vec<String> = s
            .open
            .values()
            .take(LISTED)
            .map(|r| r.url.clone())
            .collect();
        if s.open.len() > LISTED {
            out.push(format!("and {} more", s.open.len().saturating_sub(LISTED)));
        }
        let lost: u64 = s.overflow.values().fold(0, |sum, n| sum.saturating_add(*n));
        if !s.overflow.is_empty() {
            out.push(format!(
                "the set overflowed (over {MAX_OPEN}): {lost} requests were not tracked, so it cannot say they ended"
            ));
        }
        out
    }

    /// The URLs still in flight, for the failure message of a wait.
    pub(crate) fn listed(&self) -> Vec<String> {
        self.lock().open.values().map(|r| r.url.clone()).collect()
    }

    /// How many requests were ever counted (a diagnostic: it shows that the events arrive).
    pub(crate) fn inserted(&self) -> u64 {
        self.lock().inserted
    }
}

#[cfg(test)]
#[path = "inflight_tests.rs"]
mod tests;
