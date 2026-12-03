//! What the no-network layers saw (ADR 0011 section 3, "At the end of every test"): one log per test,
//! appended to from the dispatcher task and read at the end. A test fails if it holds an entry nobody
//! expected, or if an entry the test expected never came.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::error::{Error, escape_controls};

/// One thing a layer saw that a test with no network must not do. Every text from Chrome or from the
/// page is escaped when the value is made, so a message can print it as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Violation {
    /// `Fetch` failed a request (item 3).
    BlockedRequest {
        /// The URL.
        url: String,
        /// Why: another origin, another scheme.
        reason: String,
    },
    /// `Network.webSocketCreated` named a WebSocket that is not the test origin's (item 4).
    UnexpectedWebSocket {
        /// The URL.
        url: String,
    },
    /// A `securitypolicyviolation` event (item 6, section 4).
    Csp {
        /// The violated directive.
        directive: String,
        /// The blocked URI.
        blocked: String,
    },
    /// The browser (`Audits.issueAdded`) saw a CSP violation that no page-side report accounts for: the page
    /// hid or broke its reporter. The CDP side is the authoritative signal; the page side is the detail.
    CspIssue {
        /// The violated directive.
        directive: String,
        /// The blocked URL as the browser names it.
        blocked: String,
    },
    /// A page called an API the harness denies (the constructor throws): `WebTransport`.
    ForbiddenApi {
        /// The API name.
        name: String,
    },
    /// `Network.webTransportCreated`: WebTransport (QUIC over UDP) is not a `Fetch` request, not a
    /// WebSocket and not under the CSP's `connect-src` in every case; the UI never uses it.
    WebTransport {
        /// The URL.
        url: String,
    },
    /// A `<link rel=preconnect|dns-prefetch|prefetch|preload|modulepreload|prerender>` to an origin other
    /// than the page's own: speculative network that interception, the CSP and the WebSocket log do not
    /// see (item 3 of the ADR's layers list, found by the round 1 security review).
    SpeculativeLink {
        /// The link relation.
        rel: String,
        /// The `href` as written.
        url: String,
    },
    /// `Page.windowOpen` (item 7 (c)): the page asked for a window, whether or not the blocker refused.
    WindowOpen {
        /// The URL.
        url: String,
    },
    /// A target the allow-list refuses was attached (item 7 (d)); it was failed closed (every request refused) and left open.
    UnexpectedTarget {
        /// The CDP target type.
        kind: String,
        /// Its URL.
        url: String,
    },
    /// A second session for a target that already had one (item 7 (a): exactly one session per target).
    DoubleAttach {
        /// The target id.
        target: String,
    },
    /// The WebRTC wrapper refused something (item 8).
    WebRtc {
        /// What the wrapper reported.
        detail: String,
    },
    /// A layer could not be enabled on an attached target; the target was closed.
    LayerSetup {
        /// The target type.
        kind: String,
        /// The step that failed and the observed cause.
        detail: String,
    },
    /// The page's reporting binding was called with something that is not a report of this harness.
    BadReport {
        /// The payload, escaped and cut.
        payload: String,
    },
}

/// The longest peer text kept in one entry.
const TEXT_CAP: usize = 300;

/// Escapes and cuts a text from Chrome or the page.
pub(crate) fn peer_text(text: &str) -> String {
    let cut: String = text.chars().take(TEXT_CAP).collect();
    let mut escaped = escape_controls(&cut);
    if text.chars().nth(TEXT_CAP).is_some() {
        escaped.push_str("...");
    }
    escaped
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BlockedRequest { url, reason } => write!(f, "blocked request {url}: {reason}"),
            Self::UnexpectedWebSocket { url } => write!(f, "unexpected WebSocket {url}"),
            Self::Csp { directive, blocked } => {
                write!(f, "CSP violation {directive}: blocked {blocked}")
            }
            Self::CspIssue { directive, blocked } => write!(
                f,
                "CSP violation {directive}: blocked {blocked} (seen by the browser; the page's own report is missing or was hidden)"
            ),
            Self::ForbiddenApi { name } => {
                write!(f, "the page called {name}, which tests do not allow")
            }
            Self::WebTransport { url } => write!(f, "WebTransport to {url}"),
            Self::SpeculativeLink { rel, url } => {
                write!(f, "speculative link rel={rel} to {url}")
            }
            Self::WindowOpen { url } => write!(f, "window.open of {url}"),
            Self::UnexpectedTarget { kind, url } => {
                write!(f, "unexpected {kind} target attached: {url}")
            }
            Self::DoubleAttach { target } => {
                write!(f, "target {target} was attached a second time")
            }
            Self::WebRtc { detail } => write!(f, "WebRTC: {detail}"),
            Self::LayerSetup { kind, detail } => {
                write!(
                    f,
                    "a layer could not be enabled on a {kind} target: {detail}"
                )
            }
            Self::BadReport { payload } => write!(f, "unreadable page report: {payload}"),
        }
    }
}

/// The most entries kept: a page that floods its own reporting binding cannot grow the log without limit.
/// Entries past it are counted and named in the failure message.
pub(crate) const MAX_ENTRIES: usize = 1000;

#[derive(Default)]
struct Entries {
    seen: Vec<Violation>,
    /// Entries that did not fit under [`MAX_ENTRIES`].
    dropped: usize,
    expected: Vec<Violation>,
}

/// The log of one test. Cheap to clone; every clone is the same log.
#[derive(Clone, Default)]
pub struct Report {
    entries: Arc<Mutex<Entries>>,
}

impl fmt::Debug for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Report").finish_non_exhaustive()
    }
}

fn lock(m: &Mutex<Entries>) -> MutexGuard<'_, Entries> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Report {
    /// A new, empty log.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends one entry. Called from the dispatcher task; never blocks.
    pub(crate) fn add(&self, v: Violation) {
        let mut entries = lock(&self.entries);
        if entries.seen.len() < MAX_ENTRIES {
            entries.seen.push(v);
        } else {
            entries.dropped = entries.dropped.saturating_add(1);
        }
    }

    /// Declares that this test expects `v` to be reported (once per call): a test that shows that a block
    /// works registers the entry and asserts it came, it never turns a layer off.
    pub fn expect(&self, v: Violation) {
        lock(&self.entries).expected.push(v);
    }

    /// Everything reported so far, in order.
    #[must_use]
    pub fn entries(&self) -> Vec<Violation> {
        lock(&self.entries).seen.clone()
    }

    /// The end-of-test check: every entry is listed (not only the first) and fails unless a call of
    /// [`Report::expect`] matches it exactly, one expectation per entry; an expectation nothing matched
    /// fails too.
    ///
    /// **`CspIssue` coverage.** A [`Violation::CspIssue`] (the browser's own report, `Audits.issueAdded`) is
    /// *covered* by a page-side [`Violation::Csp`] of the same directive, **one issue per page report**, in
    /// whatever order they arrived; a covered issue is not listed again, and the page report is then judged
    /// as usual (an unexpected one still fails). An issue no page report covers means the page hid or broke
    /// its reporter: it fails the test whatever was expected, and an expectation of that violation is
    /// reported as never having come (the page-side report is what an expectation names).
    ///
    /// # Errors
    ///
    /// [`Error::Violations`] listing the unexpected entries and the expectations that never came.
    pub fn check(&self) -> Result<(), Error> {
        let entries = lock(&self.entries);
        let mut unmatched: Vec<&Violation> = entries.expected.iter().collect();
        let mut unexpected = Vec::new();
        // A browser-side CSP issue is covered by one page-side report of the same directive (each page
        // report covers one issue); an issue nothing covers means the page hid or broke its reporter.
        let mut claimed = vec![false; entries.seen.len()];
        let mut covered = vec![false; entries.seen.len()];
        for (i, seen) in entries.seen.iter().enumerate() {
            let Violation::CspIssue { directive, .. } = seen else {
                continue;
            };
            let page_report = entries.seen.iter().enumerate().position(|(j, v)| {
                !claimed.get(j).copied().unwrap_or(true)
                    && matches!(v, Violation::Csp { directive: d, .. } if d == directive)
            });
            if let Some(j) = page_report {
                if let Some(c) = claimed.get_mut(j) {
                    *c = true;
                }
                if let Some(c) = covered.get_mut(i) {
                    *c = true;
                }
            }
        }
        for (i, seen) in entries.seen.iter().enumerate() {
            if covered.get(i).copied().unwrap_or(false) {
                continue;
            }
            match unmatched.iter().position(|e| *e == seen) {
                Some(i) => {
                    unmatched.remove(i);
                }
                None => unexpected.push(seen.to_string()),
            }
        }
        if entries.dropped > 0 {
            unexpected.push(format!(
                "{} more entries past the {MAX_ENTRIES} kept",
                entries.dropped
            ));
        }
        if unexpected.is_empty() && unmatched.is_empty() {
            return Ok(());
        }
        Err(Error::Violations {
            unexpected,
            missing: unmatched.iter().map(ToString::to_string).collect(),
        })
    }
}

#[cfg(test)]
#[path = "report_tests.rs"]
mod tests;
