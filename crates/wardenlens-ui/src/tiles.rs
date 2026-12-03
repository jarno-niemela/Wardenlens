//! The pure parts of the live page (task #303): tile order, tile state, the offline text, the user's grid
//! preferences and the element hooks browser tests drive.
//!
//! No browser type, so the native tests cover exactly the code the browser runs. The tile state is a function of the
//! camera's [`ConnectionDto`] only: the page feeds it from the camera list today, and a later push over the
//! WebSocket (task #300) feeds the same function with the connection it carries.

use std::collections::HashMap;

use crate::api::types::{CameraDto, ConnectionDto, ConnectionState, FailureKind, Preferences};
use crate::layout::{DEFAULT_MAX_TILES, DEFAULT_MIN_TILE, TileMin};

/// Element ids and `data-` hooks of the live page that browser tests (#485) drive. A rename is a breaking change for
/// those tests.
pub mod hooks {
    /// The live page `<section>`.
    pub const PAGE: &str = "live-page";
    /// The grid container. Carries `data-columns`, `data-rows`, `data-visible`, `data-total`, `data-tile-width`,
    /// `data-tile-height` and `data-below-minimum` (`true` or `false`).
    pub const GRID: &str = "live-grid";
    /// The "+N more" strip. Always present, with `data-more-count`; its text only when the count is above 0.
    pub const MORE: &str = "live-more";
    /// The notice shown while the cameras load.
    pub const LOADING: &str = "live-loading";
    /// The notice shown when the camera list could not be read, with [`RETRY`].
    pub const ERROR: &str = "live-error";
    /// The retry button of [`ERROR`].
    pub const RETRY: &str = "live-retry";
    /// The notice shown when the registry has no camera.
    pub const EMPTY: &str = "live-empty";

    /// The class of every tile. Carries `data-camera-id`, `data-tile-state` (`idle` or `offline`) and, when offline,
    /// `data-offline-reason` and `data-offline-since` (Unix milliseconds).
    pub const TILE_CLASS: &str = "live-tile";
    /// `data-hook` of the camera name inside a tile.
    pub const HOOK_NAME: &str = "tile-name";
    /// `data-hook` of the offline reason text inside an offline tile.
    pub const HOOK_REASON: &str = "tile-offline-reason";
    /// `data-hook` of the offline time text inside an offline tile.
    pub const HOOK_SINCE: &str = "tile-offline-since";

    /// Every id above, for the uniqueness test.
    pub const IDS: &[&str] = &[PAGE, GRID, MORE, LOADING, ERROR, RETRY, EMPTY];
}

/// Why a camera is offline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfflineReason {
    /// The connection attempt timed out.
    Timeout,
    /// The camera refused the connection.
    Refused,
    /// The camera refused the credentials.
    Auth,
    /// The camera spoke an unexpected protocol.
    Protocol,
    /// Another failure.
    Other,
    /// The server reports no failure kind.
    Unknown,
}

impl OfflineReason {
    /// The reason as shown.
    pub const fn text(self) -> &'static str {
        match self {
            Self::Timeout => "Timed out",
            Self::Refused => "Connection refused",
            Self::Auth => "Authentication failed",
            Self::Protocol => "Protocol error",
            Self::Other => "Connection failed",
            Self::Unknown => "Not responding",
        }
    }

    /// The reason as the value of `data-offline-reason`.
    pub const fn attribute(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::Refused => "refused",
            Self::Auth => "auth",
            Self::Protocol => "protocol",
            Self::Other => "other",
            Self::Unknown => "unknown",
        }
    }
}

impl From<FailureKind> for OfflineReason {
    fn from(kind: FailureKind) -> Self {
        match kind {
            FailureKind::Timeout => Self::Timeout,
            FailureKind::Refused => Self::Refused,
            FailureKind::Auth => Self::Auth,
            FailureKind::Protocol => Self::Protocol,
            FailureKind::Other => Self::Other,
        }
    }
}

/// What a tile shows about its camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileState {
    /// The camera is not known to be down: streaming, degraded, connecting for the first time, or not supervised.
    Idle,
    /// The camera is down.
    Offline {
        /// Why.
        reason: OfflineReason,
        /// Since when, UTC Unix milliseconds: the latest failure, else the start of the connection state.
        since_ms: i64,
    },
}

impl TileState {
    /// The value of `data-tile-state`.
    pub const fn attribute(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Offline { .. } => "offline",
        }
    }
}

/// The tile state of a camera from its supervised connection (`None`: the camera is not supervised).
///
/// Backoff is offline. A connection that is opening is offline only when it has already failed (`attempts` above 0);
/// the first attempt is not an outage. Streaming and degraded cameras still deliver frames, so they are idle.
pub fn tile_state(connection: Option<&ConnectionDto>) -> TileState {
    let Some(c) = connection else {
        return TileState::Idle;
    };
    let down = match c.state {
        ConnectionState::Backoff => true,
        ConnectionState::Connecting => c.attempts > 0,
        ConnectionState::Streaming | ConnectionState::Degraded => false,
    };
    if !down {
        return TileState::Idle;
    }
    let kind = c.error_kind.or(c.last_failure.as_ref().map(|f| f.kind));
    TileState::Offline {
        reason: kind.map_or(OfflineReason::Unknown, OfflineReason::from),
        since_ms: c.last_failure.as_ref().map_or(c.since, |f| f.at),
    }
}

/// How long ago `since_ms` was, for the offline line: "under a minute", "5 min", "3 h" or "2 d". A `since_ms` in the
/// future (clock skew) is negative, so no unit is above 0 and it reads as "under a minute".
pub fn offline_duration(since_ms: i64, now_ms: i64) -> String {
    let seconds = now_ms.saturating_sub(since_ms).div_euclid(1000);
    let minutes = seconds.div_euclid(60);
    let hours = minutes.div_euclid(60);
    let days = hours.div_euclid(24);
    if days > 0 {
        format!("{days} d")
    } else if hours > 0 {
        format!("{hours} h")
    } else if minutes > 0 {
        format!("{minutes} min")
    } else {
        "under a minute".to_owned()
    }
}

/// The grid settings of the signed-in user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridPrefs {
    /// The most tiles to show.
    pub max_tiles: u32,
    /// The smallest tile.
    pub min_tile: TileMin,
}

impl Default for GridPrefs {
    /// The defaults used until the preferences arrive, and when they cannot be read.
    fn default() -> Self {
        Self {
            max_tiles: DEFAULT_MAX_TILES,
            min_tile: DEFAULT_MIN_TILE,
        }
    }
}

impl GridPrefs {
    /// The grid settings of the user's saved preferences. The server has validated the ranges; a zero, which it
    /// never sends, falls back to the default for that field.
    pub fn from_preferences(p: &Preferences) -> Self {
        let d = Self::default();
        let or = |value: u32, default: u32| if value == 0 { default } else { value };
        Self {
            max_tiles: or(p.grid_max, d.max_tiles),
            min_tile: TileMin {
                width: or(p.tile_min_width, d.min_tile.width),
                height: or(p.tile_min_height, d.min_tile.height),
            },
        }
    }
}

/// The position of each id's first mention in `list`.
fn rank(list: &[String]) -> HashMap<&str, usize> {
    let mut map = HashMap::new();
    for (position, id) in list.iter().enumerate() {
        map.entry(id.as_str()).or_insert(position);
    }
    map
}

/// The order of the tiles, as indices into `cameras`: cameras with active motion, then with recent motion (each in the
/// order of its list, the first mention counting), then pinned cameras in pinned order, then the rest in registry
/// order. An id that is not in the registry is ignored and a camera appears once, in its first bucket. The motion
/// lists are empty until task #326; nothing is pinned until a preference holds the pinned order.
pub fn order(
    cameras: &[CameraDto],
    active: &[String],
    recent: &[String],
    pinned: &[String],
) -> Vec<usize> {
    let (active, recent, pinned) = (rank(active), rank(recent), rank(pinned));
    let mut keyed: Vec<(usize, usize, usize)> = cameras
        .iter()
        .enumerate()
        .map(|(index, camera)| {
            let id = camera.id.as_str();
            let (bucket, position) = if let Some(&p) = active.get(id) {
                (0, p)
            } else if let Some(&p) = recent.get(id) {
                (1, p)
            } else if let Some(&p) = pinned.get(id) {
                (2, p)
            } else {
                (3, index)
            };
            (bucket, position, index)
        })
        .collect();
    keyed.sort_unstable();
    keyed.into_iter().map(|(_, _, index)| index).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::types::{LastFailureDto, ModelDto, StreamsDto};

    fn cam(id: &str) -> CameraDto {
        CameraDto {
            id: id.to_owned(),
            display_name: format!("Camera {id}"),
            model: ModelDto {
                vendor: "acme".to_owned(),
                model: "m1".to_owned(),
            },
            host: "192.0.2.10".to_owned(),
            streams: StreamsDto {
                main: "rtsp://192.0.2.10/main".to_owned(),
                sub: None,
            },
            allow_basic_auth: false,
            connection: None,
        }
    }

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    fn registry(list: &[&str]) -> Vec<CameraDto> {
        list.iter().map(|s| cam(s)).collect()
    }

    fn conn(state: ConnectionState, attempts: u32) -> ConnectionDto {
        ConnectionDto {
            state,
            since: 1_000,
            attempts,
            error_kind: None,
            last_failure: None,
        }
    }

    fn failure(kind: FailureKind, at: i64) -> LastFailureDto {
        LastFailureDto { kind, at }
    }

    #[test]
    fn order_falls_back_to_registry_order() {
        let cams = registry(&["c", "a", "b"]);
        assert_eq!(order(&cams, &[], &[], &[]), [0, 1, 2]);
        assert_eq!(order(&[], &[], &[], &[]), Vec::<usize>::new());
    }

    #[test]
    fn order_is_active_then_recent_then_pinned_then_registry() {
        let cams = registry(&["a", "b", "c", "d", "e"]);
        let got = order(&cams, &ids(&["e"]), &ids(&["d", "c"]), &ids(&["b"]));
        assert_eq!(got, [4, 3, 2, 1, 0]);
        // Pinned order wins over registry order; the rest keeps registry order.
        assert_eq!(order(&cams, &[], &[], &ids(&["c", "a"])), [2, 0, 1, 3, 4]);
    }

    #[test]
    fn order_ignores_unknown_ids_and_lists_a_camera_once() {
        let cams = registry(&["a", "b", "c"]);
        let got = order(
            &cams,
            &ids(&["ghost", "c", "c"]),
            &ids(&["c", "b"]),
            &ids(&["b", "a"]),
        );
        // c is active (first bucket only), b recent, a pinned.
        assert_eq!(got, [2, 1, 0]);
        let mut sorted = got.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, [0, 1, 2]);
    }

    #[test]
    fn the_first_mention_in_a_list_counts() {
        let cams = registry(&["a", "b", "c"]);
        // b is first (position 0) and a second (1); a last mention of b (position 2) would put a first.
        assert_eq!(order(&cams, &ids(&["b", "a", "b"]), &[], &[]), [1, 0, 2]);
    }

    #[test]
    fn order_keeps_duplicate_registry_ids_apart_by_index() {
        let cams = registry(&["a", "a", "b"]);
        assert_eq!(order(&cams, &[], &[], &[]), [0, 1, 2]);
        assert_eq!(order(&cams, &ids(&["a"]), &[], &[]).len(), 3);
    }

    #[test]
    fn unsupervised_streaming_and_degraded_are_idle() {
        assert_eq!(tile_state(None), TileState::Idle);
        for state in [ConnectionState::Streaming, ConnectionState::Degraded] {
            let mut c = conn(state, 5);
            c.last_failure = Some(failure(FailureKind::Auth, 9));
            assert_eq!(tile_state(Some(&c)), TileState::Idle, "{state:?}");
        }
    }

    #[test]
    fn backoff_is_offline_with_reason_and_time() {
        let mut c = conn(ConnectionState::Backoff, 2);
        c.error_kind = Some(FailureKind::Refused);
        c.last_failure = Some(failure(FailureKind::Refused, 5_000));
        assert_eq!(
            tile_state(Some(&c)),
            TileState::Offline {
                reason: OfflineReason::Refused,
                since_ms: 5_000
            }
        );
        // No failure recorded: unknown reason, the time the state began.
        let c = conn(ConnectionState::Backoff, 0);
        assert_eq!(
            tile_state(Some(&c)),
            TileState::Offline {
                reason: OfflineReason::Unknown,
                since_ms: 1_000
            }
        );
    }

    #[test]
    fn the_reason_comes_from_error_kind_then_the_last_failure() {
        let mut c = conn(ConnectionState::Backoff, 1);
        c.last_failure = Some(failure(FailureKind::Timeout, 7));
        assert!(matches!(
            tile_state(Some(&c)),
            TileState::Offline {
                reason: OfflineReason::Timeout,
                since_ms: 7
            }
        ));
        c.error_kind = Some(FailureKind::Auth);
        assert!(matches!(
            tile_state(Some(&c)),
            TileState::Offline {
                reason: OfflineReason::Auth,
                ..
            }
        ));
    }

    #[test]
    fn connecting_is_offline_only_after_a_failed_attempt() {
        assert_eq!(
            tile_state(Some(&conn(ConnectionState::Connecting, 0))),
            TileState::Idle
        );
        let mut c = conn(ConnectionState::Connecting, 1);
        c.error_kind = Some(FailureKind::Protocol);
        assert!(matches!(
            tile_state(Some(&c)),
            TileState::Offline {
                reason: OfflineReason::Protocol,
                since_ms: 1_000
            }
        ));
    }

    #[test]
    fn every_failure_kind_has_distinct_text_and_attribute() {
        let all = [
            FailureKind::Timeout,
            FailureKind::Refused,
            FailureKind::Auth,
            FailureKind::Protocol,
            FailureKind::Other,
        ];
        let mut texts: Vec<&str> = all.iter().map(|k| OfflineReason::from(*k).text()).collect();
        let mut attrs: Vec<&str> = all
            .iter()
            .map(|k| OfflineReason::from(*k).attribute())
            .collect();
        texts.push(OfflineReason::Unknown.text());
        attrs.push(OfflineReason::Unknown.attribute());
        for list in [&mut texts, &mut attrs] {
            list.sort_unstable();
            list.dedup();
            assert_eq!(list.len(), 6);
        }
        assert_eq!(TileState::Idle.attribute(), "idle");
        let off = TileState::Offline {
            reason: OfflineReason::Other,
            since_ms: 0,
        };
        assert_eq!(off.attribute(), "offline");
    }

    #[test]
    fn offline_duration_table() {
        let now = 1_000_000_000_000;
        for (ago_ms, text) in [
            (0, "under a minute"),
            (59_999, "under a minute"),
            (60_000, "1 min"),
            (3_599_999, "59 min"),
            (3_600_000, "1 h"),
            (86_399_999, "23 h"),
            (86_400_000, "1 d"),
            (-5_000, "under a minute"),
        ] {
            assert_eq!(offline_duration(now - ago_ms, now), text, "{ago_ms}");
        }
        // Extremes never overflow.
        assert_eq!(offline_duration(i64::MIN, i64::MAX), "106751991167 d");
        assert_eq!(offline_duration(0, 0), "under a minute");
        assert_eq!(offline_duration(i64::MAX, i64::MIN), "under a minute");
    }

    #[test]
    fn grid_prefs_default_and_from_preferences() {
        let d = GridPrefs::default();
        assert_eq!(d.max_tiles, 8);
        assert_eq!((d.min_tile.width, d.min_tile.height), (320, 180));
        let p = Preferences {
            grid_max: 12,
            recap_speed: 2,
            recent_motion_minutes: 10,
            tile_min_height: 200,
            tile_min_width: 400,
        };
        let g = GridPrefs::from_preferences(&p);
        assert_eq!(g.max_tiles, 12);
        assert_eq!((g.min_tile.width, g.min_tile.height), (400, 200));
        let zero = Preferences {
            grid_max: 0,
            tile_min_height: 0,
            tile_min_width: 0,
            ..p
        };
        assert_eq!(GridPrefs::from_preferences(&zero), d);
    }

    #[test]
    fn the_hook_ids_are_unique_and_plain() {
        let mut ids: Vec<&str> = hooks::IDS.to_vec();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), hooks::IDS.len());
        for id in hooks::IDS {
            assert!(
                id.starts_with("live-") && id.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
            );
        }
    }
}
