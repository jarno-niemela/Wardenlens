//! The pure half of live video in the browser (task #305, ADR 0008 sections 4, 5 and 8): the box reader of the HTTP
//! body, the message state machine of the WebSocket, the bounded append queue in front of the `SourceBuffer`, the
//! live-edge policy, and the player's decisions (transport, retry, fallback, when a tile streams).
//!
//! Nothing here touches a browser type, so the native tests run exactly the code the wasm player runs; `player.rs`
//! (wasm only) only moves bytes between the network, these types and the `MediaSource`.

pub mod boxes;
pub mod capabilities;
pub mod capabilities_cache;
pub mod edge;
pub mod plan;
pub mod queue;
pub mod socket;

/// The largest sample a live fragment can carry (`wardenlens_mp4::MAX_SAMPLE_LEN`, ADR 0008 section 4). The UI depends
/// on no workspace crate, so the value is repeated; `tests/` of the server crate pin the real one.
pub const MAX_SAMPLE_LEN: usize = 8 * 1024 * 1024;

/// The largest box (or WebSocket binary message) the player accepts: a sample plus the `moof` and `mdat` overhead
/// (ADR 0008 section 4: `MAX_SAMPLE_LEN + 4 KiB`).
pub const MAX_BOX: usize = MAX_SAMPLE_LEN + 4096;

/// The largest unit the reader or the socket hands out: an init segment is an `ftyp` and a `moov`, a fragment a `moof`
/// and an `mdat`, each box at most [`MAX_BOX`]. The append queue holds two of them (an init waiting and a keyframe
/// behind it), see `queue::MAX_QUEUE_BYTES`.
pub const MAX_UNIT: usize = 2 * MAX_BOX;

/// Where a stream is, for the page and for the browser tests (`data-stream-state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Not streaming: the tile is out of view, covered, offline, or the page is hidden.
    Stopped,
    /// A request or a socket is open and no media has arrived yet.
    Connecting,
    /// Media is arriving.
    Playing,
    /// The stream ended; the next attempt waits out its backoff.
    Retrying,
    /// The stream cannot work and is not retried: refused by the server, no MSE, an unplayable codec.
    Failed,
}

impl Status {
    /// The `data-stream-state` value.
    #[must_use]
    pub const fn attribute(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Connecting => "connecting",
            Self::Playing => "playing",
            Self::Retrying => "retrying",
            Self::Failed => "failed",
        }
    }
}

/// A value that is set once: the first [`Latch::settle`] wins and later ones are ignored. It is how the one task that
/// waits for a connection learns how it ended, whichever of the several callbacks (a message, the close, a stop) comes
/// first.
#[derive(Debug)]
pub struct Latch<T> {
    value: Option<T>,
    settled: bool,
}

impl<T> Default for Latch<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Latch<T> {
    /// An unsettled latch.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            value: None,
            settled: false,
        }
    }

    /// Settles the latch with `value` unless it is settled already. Returns whether this call settled it.
    pub fn settle(&mut self, value: T) -> bool {
        if self.settled {
            return false;
        }
        self.settled = true;
        self.value = Some(value);
        true
    }

    /// Whether a value was ever set (taking it does not unsettle the latch).
    #[must_use]
    pub const fn is_settled(&self) -> bool {
        self.settled
    }

    /// Takes the value, once.
    pub fn take(&mut self) -> Option<T> {
        self.value.take()
    }
}

/// Counts the media time of a connection: from its first fragment to now. An init segment is not media: a connection
/// that delivered only its init (a server that accepts and then stalls) has delivered no media, so it must not reset the
/// reconnect backoff (ADR 0008 section 1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MediaClock {
    first: Option<u64>,
}

impl MediaClock {
    /// A clock that has seen no media.
    #[must_use]
    pub const fn new() -> Self {
        Self { first: None }
    }

    /// Records a unit that arrived at `now_ms` (a monotonic millisecond count).
    pub fn unit(&mut self, unit: &Unit, now_ms: u64) {
        if !unit.is_init() {
            self.first.get_or_insert(now_ms);
        }
    }

    /// The media time at `now_ms`: 0 before the first fragment.
    #[must_use]
    pub fn elapsed(&self, now_ms: u64) -> u64 {
        self.first.map_or(0, |first| now_ms.saturating_sub(first))
    }
}

/// Why a live stream ended (the end-reason table of ADR 0008 section 5): the same five causes on both transports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EndReason {
    /// The hub started a new epoch (code 1).
    Restarted,
    /// The client did not keep up (code 2).
    Lagged,
    /// The source is gone, or the stream ended without saying why (code 3).
    SourceLost,
    /// The credential expired or was revoked (code 4).
    Auth,
    /// The service is shutting down (code 5).
    Shutdown,
}

impl EndReason {
    /// Every reason, in code order.
    pub const ALL: [EndReason; 5] = [
        EndReason::Restarted,
        EndReason::Lagged,
        EndReason::SourceLost,
        EndReason::Auth,
        EndReason::Shutdown,
    ];

    /// The `wlnd` byte of the HTTP body.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            EndReason::Restarted => 1,
            EndReason::Lagged => 2,
            EndReason::SourceLost => 3,
            EndReason::Auth => 4,
            EndReason::Shutdown => 5,
        }
    }

    /// The reason of a `wlnd` byte; `None` outside 1 to 5.
    #[must_use]
    pub fn from_code(code: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.code() == code)
    }

    /// The `reason` string of the WebSocket `end` message.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            EndReason::Restarted => "restarted",
            EndReason::Lagged => "lagged",
            EndReason::SourceLost => "source_lost",
            EndReason::Auth => "auth",
            EndReason::Shutdown => "shutdown",
        }
    }

    /// The reason of a WebSocket `end` string; `None` for an unknown one.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.name() == name)
    }
}

/// What a unit of media is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitKind {
    /// `ftyp` and `moov`: starts a stream, appended before any fragment.
    Init,
    /// `moof` and `mdat`. `keyframe` is whether its first sample is a sync sample.
    Fragment {
        /// Whether decoding can start here.
        keyframe: bool,
    },
}

/// One thing to append to the `SourceBuffer`: the init segment or one fragment, as the bytes the server sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    /// Init or fragment.
    pub kind: UnitKind,
    /// The bytes, whole boxes.
    pub bytes: Vec<u8>,
}

impl Unit {
    /// Whether this is an init segment.
    #[must_use]
    pub const fn is_init(&self) -> bool {
        matches!(self.kind, UnitKind::Init)
    }

    /// Whether this unit is a point a decoder can start from: an init segment or a keyframe fragment.
    #[must_use]
    pub const fn is_entry_point(&self) -> bool {
        matches!(
            self.kind,
            UnitKind::Init | UnitKind::Fragment { keyframe: true }
        )
    }
}

/// The `Stream` of ADR 0008: which of a camera's streams a tile asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    /// The camera's main stream (full screen).
    Main,
    /// The camera's sub stream (tiles).
    Sub,
}

impl Role {
    /// The query value.
    #[must_use]
    pub const fn query(self) -> &'static str {
        match self {
            Role::Main => "main",
            Role::Sub => "sub",
        }
    }
}

/// The `Mode` of ADR 0008: every access unit, or keyframes only (a still per GOP, cheap for an idle tile).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Every access unit.
    All,
    /// Keyframes only.
    Keyframes,
}

impl Mode {
    /// The query value.
    #[must_use]
    pub const fn query(self) -> &'static str {
        match self {
            Mode::All => "all",
            Mode::Keyframes => "keyframes",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn end_reason_codes_and_names_round_trip_and_match_the_adr_table() {
        let table = [
            (1_u8, "restarted", EndReason::Restarted),
            (2, "lagged", EndReason::Lagged),
            (3, "source_lost", EndReason::SourceLost),
            (4, "auth", EndReason::Auth),
            (5, "shutdown", EndReason::Shutdown),
        ];
        for (code, name, reason) in table {
            assert_eq!(reason.code(), code);
            assert_eq!(reason.name(), name);
            assert_eq!(EndReason::from_code(code), Some(reason));
            assert_eq!(EndReason::from_name(name), Some(reason));
        }
        for code in [0_u8, 6, 7, 255] {
            assert_eq!(EndReason::from_code(code), None, "{code}");
        }
        for name in ["", "Lagged", "lag", "source-lost", "shutdown "] {
            assert_eq!(EndReason::from_name(name), None, "{name:?}");
        }
    }

    #[test]
    fn only_init_and_keyframes_are_entry_points() {
        let unit = |kind| Unit {
            kind,
            bytes: Vec::new(),
        };
        assert!(unit(UnitKind::Init).is_entry_point());
        assert!(unit(UnitKind::Fragment { keyframe: true }).is_entry_point());
        assert!(!unit(UnitKind::Fragment { keyframe: false }).is_entry_point());
        assert!(unit(UnitKind::Init).is_init());
        assert!(!unit(UnitKind::Fragment { keyframe: true }).is_init());
    }

    #[test]
    fn a_latch_keeps_the_first_value_and_gives_it_once() {
        let mut latch = Latch::new();
        assert!(!latch.is_settled());
        assert_eq!(latch.take(), None::<u8>);
        assert!(latch.settle(1));
        assert!(!latch.settle(2));
        assert!(latch.is_settled());
        assert_eq!(latch.take(), Some(1));
        assert_eq!(latch.take(), None);
        // Taken is still settled: a late callback cannot start a second outcome.
        assert!(!latch.settle(3));
        assert_eq!(latch.take(), None);
    }

    #[test]
    fn only_a_fragment_starts_the_media_clock() {
        let unit = |kind| Unit {
            kind,
            bytes: Vec::new(),
        };
        let init = unit(UnitKind::Init);
        let delta = unit(UnitKind::Fragment { keyframe: false });
        let key = unit(UnitKind::Fragment { keyframe: true });
        let mut clock = MediaClock::new();
        assert_eq!(clock.elapsed(5_000), 0);
        clock.unit(&init, 1_000);
        assert_eq!(
            clock.elapsed(60_000),
            0,
            "an init-only connection has no media time"
        );
        clock.unit(&delta, 2_000);
        assert_eq!(clock.elapsed(12_000), 10_000);
        clock.unit(&key, 9_000);
        assert_eq!(
            clock.elapsed(12_000),
            10_000,
            "the first fragment starts it, no later unit moves it"
        );
        assert_eq!(
            clock.elapsed(1_000),
            0,
            "a clock that went backwards saturates"
        );
        let mut keyed = MediaClock::new();
        keyed.unit(&key, 100);
        assert_eq!(keyed.elapsed(150), 50);
    }

    #[test]
    fn the_unit_bound_is_two_boxes() {
        assert_eq!(MAX_UNIT, 2 * MAX_BOX);
    }

    #[test]
    fn query_values_are_the_adr_ones() {
        assert_eq!(Role::Main.query(), "main");
        assert_eq!(Role::Sub.query(), "sub");
        assert_eq!(Mode::All.query(), "all");
        assert_eq!(Mode::Keyframes.query(), "keyframes");
    }
}
