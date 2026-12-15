//! The player's decisions, as pure functions (ADR 0008 sections 1, 4 and 8): which transport, what an HTTP answer
//! means, how long to wait before a reconnect, when a tile falls back to a cheaper stream, and when a tile streams at all.

use super::capabilities::Capabilities;
use super::{EndReason, Mode, Role};

/// How a tile receives video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    /// A long-lived `fetch` of the HTTP route (a client classed `local`; h2 multiplexes the tiles).
    Http,
    /// fMP4 over the WebSocket (a client classed `remote`, or a tile the HTTP budget has no room for).
    Ws,
}

/// The live streams one connection may carry over HTTP at once (ADR 0008 section 8's default); the rest use `WebSockets`.
pub const LIVE_STREAMS_PER_CONNECTION: usize = 10;

/// What the page's connection to the server multiplexes, as the page itself read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    /// HTTP/2 or HTTP/3: many live requests share the connection.
    Multiplexed,
    /// A positive reading of HTTP/1.0 or HTTP/1.1: a browser opens about six connections per host, so a few HTTP live
    /// tiles would starve every other request. The server's advice never overrides this reading.
    Http1,
    /// The page could not tell (an empty `nextHopProtocol`, or a value it does not recognise). Not multiplexed, but the
    /// server's `http` advice may apply.
    Unknown,
}

impl Protocol {
    /// Reads `PerformanceNavigationTiming.nextHopProtocol`: `h2` and `h3` are multiplexed, exactly `http/1.0` and
    /// `http/1.1` are a positive HTTP/1.x reading, and anything else (empty, a draft, another case) is unknown.
    #[must_use]
    pub fn from_next_hop(next_hop: &str) -> Self {
        match next_hop {
            "h2" | "h3" => Protocol::Multiplexed,
            "http/1.0" | "http/1.1" => Protocol::Http1,
            _ => Protocol::Unknown,
        }
    }
}

/// The class of the client, as far as the page can tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// Not refused HTTP (the page cannot know more: the server answers `403 transport_not_allowed` to a remote client).
    Local,
    /// Refused HTTP live.
    Remote,
}

/// The transport of a tile that opens a stream now, with `open_http` tiles holding an HTTP stream already (ADR 0008
/// section 8): HTTP only on a multiplexed connection, for a local client, and within the per-connection budget.
#[must_use]
pub const fn pick_transport(protocol: Protocol, class: Class, open_http: usize) -> Transport {
    pick_transport_with(protocol, class, open_http, Capabilities::NONE)
}

/// [`pick_transport`] when the server has said what it knows (the live capabilities document, ADR 0008 section 8, #570):
/// `recommended: ws` always wins, and `recommended: http` replaces the page's reading of the protocol unless the page
/// positively read HTTP/1.x ([`Protocol::Http1`]): behind a trusted proxy the server describes the proxy's hop, not the
/// browser's, and the browser's own pool of about six connections per host is what an HTTP tile would starve.
/// `live_streams_per_connection` replaces the default budget. A value the document did not give is detected as before,
/// so [`Capabilities::NONE`] is exactly [`pick_transport`]. The page's own class still counts: a page that was refused
/// HTTP (`class` remote) uses the WebSocket whatever the server advised.
#[must_use]
pub const fn pick_transport_with(
    protocol: Protocol,
    class: Class,
    open_http: usize,
    known: Capabilities,
) -> Transport {
    let budget = match known.live_streams_per_connection {
        Some(n) => n,
        None => LIVE_STREAMS_PER_CONNECTION,
    };
    let multiplexed = match known.recommended {
        Some(Transport::Http) => !matches!(protocol, Protocol::Http1),
        Some(Transport::Ws) => false,
        None => matches!(protocol, Protocol::Multiplexed),
    };
    match class {
        Class::Local if multiplexed && open_http < budget => Transport::Http,
        _ => Transport::Ws,
    }
}

/// Why the server refused the request for good: retrying the same request cannot help.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// No such camera, or no such stream (`404`).
    NotFound,
    /// The codec or the stream cannot be played (`422`: `codec_unsupported`, `b_frames_unsupported`).
    Unsupported,
    /// Another `403` (not the transport class): the request is not allowed.
    Forbidden,
    /// Another `4xx`: the request is wrong.
    Rejected,
}

/// What an answer to the HTTP live request means for the player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// `200`: read the body.
    Stream,
    /// The client may not (`403 transport_not_allowed`) or cannot (`503 use_ws`, the connection's stream budget is
    /// spent) use HTTP: open the WebSocket. Never shown to the user (ADR 0008 section 4).
    UseWs,
    /// Try again after this many seconds (`408`, `429`, `503`, and a server error), which the section 1 backoff may stretch.
    Retry {
        /// The delay the server asked for (`Retry-After`), or a default, bounded.
        after_secs: u32,
    },
    /// `401`: the session is over.
    SessionEnded,
    /// Do not retry.
    Refused(Why),
}

/// The delay when a retryable answer names none, seconds.
pub const DEFAULT_RETRY_SECS: u32 = 5;
/// The longest delay the server can make the player wait, seconds.
pub const MAX_RETRY_SECS: u32 = 60;

/// Reads an HTTP answer: the status, the `code` of the JSON error body when there is one, and `Retry-After`.
#[must_use]
pub fn answer(status: u16, code: Option<&str>, retry_after: Option<u32>) -> Answer {
    let retry = || Answer::Retry {
        after_secs: retry_after
            .unwrap_or(DEFAULT_RETRY_SECS)
            .clamp(1, MAX_RETRY_SECS),
    };
    match (status, code) {
        (200, _) => Answer::Stream,
        (401, _) => Answer::SessionEnded,
        (403, Some("transport_not_allowed")) | (503, Some("use_ws")) => Answer::UseWs,
        (403, _) => Answer::Refused(Why::Forbidden),
        (404, _) => Answer::Refused(Why::NotFound),
        (422, _) => Answer::Refused(Why::Unsupported),
        // `408` is the API's own request timeout (a slow handler): transient, not a wrong request.
        (408 | 429 | 503 | 500..=599, _) => retry(),
        (400..=499, _) => Answer::Refused(Why::Rejected),
        // A `2xx` other than 200, a `3xx` (the transport refuses redirects) or a status no server sends.
        _ => retry(),
    }
}

/// Whether a stream that ended for `reason` ends the page's session (#647): only the credential's own end does (the
/// `4401` close or the `wlnd` end byte 4). The player ends the session at once, under the token the connection was opened
/// under, instead of waiting for the page's next call to meet the `401`.
#[must_use]
pub const fn ends_session(reason: EndReason) -> bool {
    matches!(reason, EndReason::Auth)
}

/// The first delay of the reconnect backoff, milliseconds.
pub const BACKOFF_FIRST_MS: u32 = 500;
/// The longest delay of the reconnect backoff, milliseconds.
pub const BACKOFF_MAX_MS: u32 = 8_000;
/// A connection that delivered media for this long (milliseconds) resets the backoff.
pub const BACKOFF_RESET_MEDIA_MS: u64 = 10_000;

/// The reconnect backoff of ADR 0008 section 1: 0.5 s doubling to 8 s, jittered, and reset once a connection has
/// delivered media for at least 10 s (and not otherwise).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Backoff {
    failures: u32,
}

impl Backoff {
    /// A backoff at its first step.
    #[must_use]
    pub const fn new() -> Self {
        Self { failures: 0 }
    }

    /// The delay before the next attempt, in milliseconds, and the step after it. `jitter` is a number of
    /// thousandths (0 to 1000, larger is clamped) that scales the delay between half and the whole of its step, so
    /// tiles that failed together do not retry together.
    pub fn next_delay_ms(&mut self, jitter: u32) -> u32 {
        let step = BACKOFF_FIRST_MS
            .checked_shl(self.failures.min(16))
            .unwrap_or(BACKOFF_MAX_MS)
            .min(BACKOFF_MAX_MS);
        self.failures = self.failures.saturating_add(1);
        let jitter = jitter.min(1000);
        // half the step plus up to half again: never longer than the step, never shorter than half of it.
        let half = step / 2;
        half.saturating_add(half.saturating_mul(jitter) / 1000)
    }

    /// A connection ended after delivering media for `media_ms`.
    pub fn connection_ended(&mut self, media_ms: u64) {
        if media_ms >= BACKOFF_RESET_MEDIA_MS {
            self.failures = 0;
        }
    }
}

/// What a tile asks the server for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Profile {
    /// Which stream.
    pub stream: Role,
    /// Which mode.
    pub mode: Mode,
}

/// Lagged ends that trigger a fallback.
pub const LAG_LIMIT: usize = 3;
/// The window of those lagged ends, milliseconds (5 minutes).
pub const LAG_WINDOW_MS: u64 = 300_000;
/// Restarted ends that trigger the keyframes mode.
pub const RESTART_LIMIT: usize = 3;
/// The window of those restarted ends, milliseconds.
pub const RESTART_WINDOW_MS: u64 = 60_000;

/// Counts a tile's ends and moves it to a cheaper profile (ADR 0008 section 8): after three `lagged` within five
/// minutes the main stream falls back to the sub stream (a camera with none: straight to keyframes), then the sub
/// stream to keyframes only; after three
/// `restarted` within 60 seconds the tile switches to keyframes only. Time is a monotonic millisecond count.
#[derive(Debug, Clone)]
pub struct Escalation {
    profile: Profile,
    has_sub: bool,
    lagged: Vec<u64>,
    restarted: Vec<u64>,
}

impl Escalation {
    /// Starts at `profile`, for a camera that has a sub stream.
    #[must_use]
    pub const fn new(profile: Profile) -> Self {
        Self {
            profile,
            has_sub: true,
            lagged: Vec::new(),
            restarted: Vec::new(),
        }
    }

    /// For a camera with no sub stream: the main stream never falls back to a sub stream that answers `404` forever; it
    /// goes straight to keyframes of the main stream.
    #[must_use]
    pub const fn without_sub(mut self) -> Self {
        self.has_sub = false;
        self
    }

    /// The profile to ask for now.
    #[must_use]
    pub const fn profile(&self) -> Profile {
        self.profile
    }

    /// Records that the stream ended with `reason` at `now_ms`. Returns the new profile when this end changed it.
    pub fn on_end(&mut self, reason: EndReason, now_ms: u64) -> Option<Profile> {
        let before = self.profile;
        match reason {
            EndReason::Lagged => {
                if hit(&mut self.lagged, now_ms, LAG_WINDOW_MS, LAG_LIMIT) {
                    self.profile = match self.profile {
                        Profile {
                            stream: Role::Main,
                            mode,
                        } if self.has_sub => Profile {
                            stream: Role::Sub,
                            mode,
                        },
                        Profile {
                            stream,
                            mode: Mode::All,
                        } => Profile {
                            stream,
                            mode: Mode::Keyframes,
                        },
                        keep => keep,
                    };
                }
            }
            EndReason::Restarted => {
                if hit(
                    &mut self.restarted,
                    now_ms,
                    RESTART_WINDOW_MS,
                    RESTART_LIMIT,
                ) {
                    self.profile.mode = Mode::Keyframes;
                }
            }
            EndReason::SourceLost | EndReason::Auth | EndReason::Shutdown => {}
        }
        (self.profile != before).then_some(self.profile)
    }
}

/// Records an event at `now` among `times`, forgets those older than `window`, and says whether `limit` of them are
/// now within it. The list is cleared when the limit is reached, so the next fallback needs `limit` new events.
fn hit(times: &mut Vec<u64>, now: u64, window: u64, limit: usize) -> bool {
    times.retain(|&t| now.saturating_sub(t) <= window);
    times.push(now);
    if times.len() >= limit {
        times.clear();
        true
    } else {
        false
    }
}

/// Whether a tile holds a live stream: it is in the viewport, the page is visible, and nothing covers it (the
/// full-screen view). Anything else closes the request (ADR 0008 section 8: a hidden tab must not hold live permits).
#[must_use]
pub const fn should_stream(in_view: bool, page_visible: bool, covered: bool) -> bool {
    in_view && page_visible && !covered
}

/// The least distance a downward swipe travels to close the full-screen view, in CSS pixels.
pub const SWIPE_MIN_PX: f64 = 80.0;

/// Whether a touch that moved `dx` and `dy` pixels (down is positive) is a swipe down: far enough, and more vertical
/// than horizontal by a factor of two.
#[must_use]
pub fn is_swipe_down(dx: f64, dy: f64) -> bool {
    dx.is_finite() && dy.is_finite() && dy >= SWIPE_MIN_PX && dy > 2.0 * dx.abs()
}

/// The WebSocket URL for a page at `protocol` (`location.protocol`) on `host` (`location.host`) and a
/// `path_and_query` that starts with `/`: `wss` for `https:`, `ws` for `http:`, nothing for anything else. The two come
/// from `location`, so the socket is always to the page's own origin whatever the host is called (a LAN or container
/// name with an underscore, or the longest DNS name with a port, is a host the browser loaded the page from); only an
/// empty host and one with a character that no host can hold and that would move the URL's authority (the WHATWG
/// forbidden host code points: controls, space and `# / < > ? @ \ ^ | %`) are refused. That is a deny-list of
/// separators, not an allow-list of names, and it has no length cap.
#[must_use]
pub fn ws_url(protocol: &str, host: &str, path_and_query: &str) -> Option<String> {
    let scheme = match protocol {
        "https:" => "wss",
        "http:" => "ws",
        _ => return None,
    };
    let sound = !host.is_empty()
        && !host
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || "#/<>?@\\^|%".contains(c));
    (sound && path_and_query.starts_with('/')).then(|| format!("{scheme}://{host}{path_and_query}"))
}

/// How long to wait after a retryable HTTP answer, milliseconds: the server's `Retry-After` (`after_secs`) or the
/// reconnect backoff's next jittered delay, whichever is longer (ADR 0008 sections 1 and 4), so a server that asks for
/// little never gets a tighter loop than the backoff, and one that asks for much is obeyed.
#[must_use]
pub const fn retry_wait_ms(after_secs: u32, backoff_ms: u32) -> u32 {
    let asked = after_secs.saturating_mul(1000);
    if asked > backoff_ms {
        asked
    } else {
        backoff_ms
    }
}

#[cfg(test)]
#[path = "plan_tests.rs"]
mod tests;
