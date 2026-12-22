//! The pure parts of the live page (task #303): tile order, tile state, the offline text, the user's grid
//! preferences and the element hooks browser tests drive.
//!
//! No browser type, so the native tests cover exactly the code the browser runs. The tile state is a function of the
//! camera's [`ConnectionDto`] only: the page feeds it from the camera list today, and a later push over the
//! WebSocket (task #300) feeds the same function with the connection it carries.

use std::collections::{BTreeMap, BTreeSet};

use crate::api::types::{CameraDto, ConnectionDto, ConnectionState, FailureKind, Preferences};
use crate::layout::{DEFAULT_MAX_TILES, DEFAULT_MIN_TILE, TileMin};
use crate::motion::{DEFAULT_RECAP_SPEED, DEFAULT_RECENT_MINUTES, recap_speed, window_ms};
use crate::stream::plan::{Profile, should_stream};
use crate::stream::{Mode, Role};

/// Element ids and `data-` hooks of the live page that browser tests (#485) drive. A rename is a breaking change for
/// those tests.
pub mod hooks {
    /// The live page `<section>`. Also (task #326): `data-motion-feed` (`connecting` or `synced`: the event socket's snapshot has
    /// arrived) and `data-motion-now` (the motion clock, Unix milliseconds, moved once a second).
    pub const PAGE: &str = "live-page";
    /// The grid container. Carries `data-columns`, `data-rows`, `data-visible`, `data-total`, `data-tile-width`,
    /// `data-tile-height` and `data-below-minimum` (`true` or `false`).
    pub const GRID: &str = "live-grid";
    /// The "+N more" strip. Always present, with `data-more-count`; its text only when the count is above 0.
    pub const MORE: &str = "live-more";
    /// The notice above the grid: always present, with `data-notice` (`none`, `loading`, `error` or `empty`) and the
    /// attribute `hidden` while it is `none`. The retry button [`RETRY`] exists only while it is `error`.
    pub const NOTICE: &str = "live-notice";
    /// The retry button of the `error` notice.
    pub const RETRY: &str = "live-retry";
    /// The stale notice, present only while the last refresh failed and the list on screen is old; carries
    /// `data-updated-at` (Unix milliseconds of the last good read).
    pub const STALE: &str = "live-stale";

    /// The class of every tile. Carries `data-camera-id`, `data-tile-state` (`idle` or `offline`) and, when offline,
    /// `data-offline-reason` and `data-offline-since` (Unix milliseconds of the latest failure, else of the state start;
    /// not the start of the outage). Also (task #326): `data-motion` (`active`, `recent` or `idle`, `motion::Motion`),
    /// `data-position` (the tile's place in the order, 0 first, among the tiles shown) and `data-recap` (`none`,
    /// `loading`, `playing`, `paused`, `failed` (will ask again) or `gave-up` (refused for good): the amber tile's recap loop; `data-recap-speed` is its playback rate
    /// while it plays).
    pub const TILE_CLASS: &str = "live-tile";
    /// `data-hook` of the camera name inside a tile.
    pub const HOOK_NAME: &str = "tile-name";
    /// `data-hook` of the offline reason text inside an offline tile.
    pub const HOOK_REASON: &str = "tile-offline-reason";
    /// `data-hook` of the offline time text inside an offline tile.
    pub const HOOK_SINCE: &str = "tile-offline-since";

    /// The full-screen view (task #305): a dialog over the grid. Carries `data-camera-id`, `data-view` (`live` or
    /// `recorded`, task #309), `data-stream-state` (`stopped`, `connecting`, `playing`, `retrying` or `failed`) and
    /// `data-transport` (`none`, `http` or `ws`).
    pub const FULL: &str = "live-full";
    /// The `<video>` of the full-screen view.
    pub const FULL_VIDEO: &str = "live-full-video";
    /// The close button of the full-screen view.
    pub const FULL_CLOSE: &str = "live-full-close";
    /// The bar under the video of the full-screen view (task #309): the timeline and the controls. Carries
    /// `data-clip-state` (`none`, `loading`, `no-recording`, `busy`, `too-large`, `unplayable` or `failed`),
    /// `data-clip-start` and `data-clip-end` (Unix ms of the clip that plays, absent when none does), `data-playhead` (Unix
    /// ms, absent when live), `data-speed` (thousandths) and `data-saved` (downloads handed to the browser so far).
    pub const PLAYBACK: &str = "live-playback";
    /// The notice of the bar: always present, `hidden` while the clip state is `none`.
    pub const PLAYBACK_NOTICE: &str = "live-playback-notice";
    /// The timeline, a slider over the last hour. Carries `data-recordings` (`loading`, `ready` or `failed`),
    /// `data-spans` (the recorded stretches drawn), `data-window-start` and `data-window-end` (Unix ms). Its
    /// `.timeline-span` children are the recorded stretches and `.timeline-playhead` is the playhead.
    pub const TIMELINE: &str = "live-timeline";
    /// The time of the playhead, or "Live".
    pub const PLAYBACK_CLOCK: &str = "live-playback-clock";
    /// The previous-recording button.
    pub const PREVIOUS: &str = "live-previous";
    /// The next-recording button.
    pub const NEXT: &str = "live-next";
    /// The speed button.
    pub const SPEED: &str = "live-speed";
    /// The download button.
    pub const DOWNLOAD: &str = "live-download";
    /// The go-live button.
    pub const GO_LIVE: &str = "live-go-live";
    /// The recap loop of a tile (task #326): a `<video>` over the live one, shown only while a recap plays.
    pub const RECAP_VIDEO_CLASS: &str = "tile-recap";
    /// The class of an event marker on the full-screen timeline (task #326): a `rect` per event of the camera in the
    /// timeline's window. `data-events` on [`TIMELINE`] counts them.
    pub const TIMELINE_EVENT_CLASS: &str = "timeline-event";
    /// The class of the link that covers a tile and opens it full screen.
    pub const OPEN_CLASS: &str = "tile-open";
    /// `data-hook` of that link.
    pub const HOOK_OPEN: &str = "tile-open";

    /// Every id above, for the uniqueness test.
    pub const IDS: &[&str] = &[
        PAGE,
        GRID,
        MORE,
        NOTICE,
        RETRY,
        STALE,
        FULL,
        FULL_VIDEO,
        FULL_CLOSE,
        PLAYBACK,
        PLAYBACK_NOTICE,
        TIMELINE,
        PLAYBACK_CLOCK,
        PREVIOUS,
        NEXT,
        SPEED,
        DOWNLOAD,
        GO_LIVE,
    ];
}

/// What a tile asks the server for (task #305, ADR 0008 sections 3 and 8): the sub stream, every access unit, when the
/// camera has a sub stream; otherwise the main stream in `keyframes` mode, a still per GOP that costs a few percent of
/// the bitrate and needs no second RTSP session ("cheap idle tiles from the main hub's keyframes").
#[must_use]
pub const fn tile_profile(has_sub_stream: bool) -> Profile {
    if has_sub_stream {
        Profile {
            stream: Role::Sub,
            mode: Mode::All,
        }
    } else {
        Profile {
            stream: Role::Main,
            mode: Mode::Keyframes,
        }
    }
}

/// Whether a tile holds a live request: the pure `should_stream` (in the viewport, page visible, nothing covering it) and a
/// camera that is not offline (an offline camera has no stream to ask for; the tile shows why instead).
#[must_use]
pub fn tile_streams(in_view: bool, page_visible: bool, covered: bool, state: &TileState) -> bool {
    should_stream(in_view, page_visible, covered) && matches!(state, TileState::Idle)
}

/// How far the first read of the camera list has come.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Load {
    /// Nothing read yet.
    #[default]
    Loading,
    /// The list has been read at least once (it may be stale, see [`hooks::STALE`]).
    Ready,
    /// The first read failed.
    Failed,
}

/// The notice above the grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    /// Nothing to say.
    None,
    /// The first read is under way.
    Loading,
    /// The first read failed; a retry is offered.
    Error,
    /// The registry has no camera.
    Empty,
}

impl Notice {
    /// The notice for a load state and whether the list is empty.
    pub const fn of(load: Load, empty: bool) -> Self {
        match load {
            Load::Loading => Self::Loading,
            Load::Failed => Self::Error,
            Load::Ready if empty => Self::Empty,
            Load::Ready => Self::None,
        }
    }

    /// The value of `data-notice`.
    pub const fn attribute(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Loading => "loading",
            Self::Error => "error",
            Self::Empty => "empty",
        }
    }

    /// The text shown.
    pub const fn text(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Loading => "Loading cameras\u{2026}",
            Self::Error => "Could not read the cameras.",
            Self::Empty => "No cameras are set up.",
        }
    }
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
    /// Wardenlens refused to make the connection (operating mode or address class).
    Denied,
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
            Self::Denied => "Blocked by Wardenlens",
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
            Self::Denied => "denied",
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
            FailureKind::Denied => Self::Denied,
            FailureKind::Other => Self::Other,
        }
    }
}

/// What a tile shows about its camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileState {
    /// The camera is not known to be down: streaming, connecting for the first time, or not supervised.
    Idle,
    /// The camera is down: backing off, degraded (the retry budget is spent and retries continue: the longest
    /// outage there is), or connecting again after a failure.
    Offline {
        /// Why.
        reason: OfflineReason,
        /// The time of the latest report about the outage, UTC Unix milliseconds: the latest failure, else the start
        /// of the current connection state. It is NOT the start of the outage: both move on every attempt, and the
        /// API does not expose the outage start yet. [`offline_time_text`] words it truthfully.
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
/// Backoff and degraded are offline. Degraded is "the retry budget is spent; retries continue in the background": the
/// longest outage, and the only state that carries `error_kind`. A connection that is opening is offline when it has
/// already failed (`attempts` above 0): `attempts` counts failures since the connection was last stable, so a
/// degraded camera's background retry (degraded, connecting, degraded) stays offline throughout, while the first
/// attempt of a camera is not an outage. Only a streaming camera is idle.
pub fn tile_state(connection: Option<&ConnectionDto>) -> TileState {
    let Some(c) = connection else {
        return TileState::Idle;
    };
    let down = match c.state {
        ConnectionState::Backoff | ConnectionState::Degraded => true,
        ConnectionState::Connecting => c.attempts > 0,
        ConnectionState::Streaming => false,
    };
    if !down {
        return TileState::Idle;
    }
    let kind = c.error_kind.or(c.last_failure.as_ref().map(|f| f.kind));
    TileState::Offline {
        reason: kind.map_or(OfflineReason::Unknown, OfflineReason::from),
        since_ms: reported_at(c),
    }
}

/// The time of the latest report: the latest failure, else the start of the connection state.
fn reported_at(c: &ConnectionDto) -> i64 {
    c.last_failure.as_ref().map_or(c.since, |f| f.at)
}

/// The offline line of a tile, worded for what the data says: "last failed 3 h ago" when a failure is recorded, else
/// "state changed 3 h ago". It never claims how long the camera has been down, which the API does not tell.
pub fn offline_time_text(c: &ConnectionDto, now_ms: i64) -> String {
    let ago = offline_duration(reported_at(c), now_ms);
    if c.last_failure.is_some() {
        format!("last failed {ago} ago")
    } else {
        format!("state changed {ago} ago")
    }
}

/// The notice when the camera list could not be refreshed: how long ago it was last read.
pub fn stale_text(updated_ms: i64, now_ms: i64) -> String {
    format!(
        "Not updated for {}; showing the last list.",
        offline_duration(updated_ms, now_ms)
    )
}

/// How long a refresh may stay in flight before another one is allowed to start (and supersede it), milliseconds.
pub const REFRESH_STALL_MS: i64 = 30_000;

/// Whether a refresh may start: not while one started less than [`REFRESH_STALL_MS`] ago is still pending.
pub fn may_start_refresh(in_flight_since_ms: Option<i64>, now_ms: i64) -> bool {
    in_flight_since_ms.is_none_or(|since| now_ms.saturating_sub(since) >= REFRESH_STALL_MS)
}

/// The cameras with each id once, the first mention winning. The live grid keys its tiles by id, so a registry that
/// repeats an id must not reach it.
pub fn dedupe_by_id(cameras: Vec<CameraDto>) -> Vec<CameraDto> {
    let mut seen = BTreeSet::new();
    cameras
        .into_iter()
        .filter(|c| seen.insert(c.id.clone()))
        .collect()
}

/// A flag as the text of a `data-` attribute: always `true` or `false`, never present or absent.
pub const fn flag(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

/// How long ago `since_ms` was, for the time lines: "under a minute", "5 min", "3 h" or "2 d". A `since_ms` in the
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
    /// How far back "recent motion" looks, milliseconds (`recent_motion_minutes`, task #326).
    pub recent_window_ms: i64,
    /// The speed recaps loop at (`recap_speed`, task #326).
    pub recap_speed: u32,
}

impl Default for GridPrefs {
    /// The defaults used until the preferences arrive, and when they cannot be read.
    fn default() -> Self {
        Self {
            max_tiles: DEFAULT_MAX_TILES,
            min_tile: DEFAULT_MIN_TILE,
            recent_window_ms: window_ms(DEFAULT_RECENT_MINUTES),
            recap_speed: DEFAULT_RECAP_SPEED,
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
            // Zero falls back to the default and a value outside the range is clamped (`motion`).
            recent_window_ms: window_ms(p.recent_motion_minutes),
            recap_speed: recap_speed(p.recap_speed),
        }
    }
}

/// The position of each id's first mention in `list`.
fn rank(list: &[String]) -> BTreeMap<&str, usize> {
    let mut map = BTreeMap::new();
    for (position, id) in list.iter().enumerate() {
        map.entry(id.as_str()).or_insert(position);
    }
    map
}

/// The order of the tiles, as indices into `cameras`: cameras with active motion, then with recent motion (each in the
/// order of its list, the first mention counting), then pinned cameras in pinned order, then the rest in registry
/// order. An id that is not in the registry is ignored and a camera appears once, in its first bucket. The motion
/// lists come from `motion::MotionStore::lists` (task #326); nothing is pinned until a preference holds the pinned order.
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

/// A key the grid of tiles takes over (#619): `Tab` and the arrows, `Home` and `End`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusKey {
    /// Tab, with Shift for the other way.
    Tab,
    /// Arrow right: the next tile.
    Right,
    /// Arrow left: the previous tile.
    Left,
    /// Arrow down: the tile one row below.
    Down,
    /// Arrow up: the tile one row above.
    Up,
    /// Home: the first tile.
    Home,
    /// End: the last tile.
    End,
}

impl FocusKey {
    /// The key a `KeyboardEvent.key` names, if the grid takes it.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "Tab" => Some(Self::Tab),
            "ArrowRight" => Some(Self::Right),
            "ArrowLeft" => Some(Self::Left),
            "ArrowDown" => Some(Self::Down),
            "ArrowUp" => Some(Self::Up),
            "Home" => Some(Self::Home),
            "End" => Some(Self::End),
            _ => None,
        }
    }
}

impl FocusKey {
    /// Whether the grid takes the key with the Shift state `shift`: Shift belongs to Tab, and with an arrow, Home or End the
    /// browser keeps the key (selection, caret browsing).
    #[must_use]
    pub const fn taken_with_shift(self, shift: bool) -> bool {
        matches!(self, Self::Tab) || !shift
    }
}

/// The ids of the shown tiles in the order of the DOM, so that no tile that stays shown is moved (#731). The grid's keyed `<For>`
/// (tachys) diffs by index: a kept tile is re-inserted, and so loses focus (Chromium blurs a focused element that is taken out)
/// and pauses its video, when its index changes by anything other than the removals before it. An index shift caused by removals
/// alone is not a DOM move. The rule: walk `previous` (each id once); keep every id that stays shown; replace each id that goes
/// with the next newcomer (a shown id not in `previous`, in registry order, `registry` being every camera id) while newcomers
/// remain, and otherwise drop it, which closes the gap; append the newcomers left over. With nothing `previous` the result is
/// the registry order. Visual order is the CSS `order` of each tile and does not depend on this.
#[must_use]
pub fn dom_slots(previous: &[String], shown: &[String], registry: &[String]) -> Vec<String> {
    let wanted: BTreeSet<&str> = shown.iter().map(String::as_str).collect();
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let before: Vec<&str> = previous
        .iter()
        .map(String::as_str)
        .filter(|id| seen.insert(id))
        .collect();
    let mut newcomers: Vec<&str> = wanted
        .iter()
        .copied()
        .filter(|id| !seen.contains(id))
        .collect();
    newcomers.sort_by_key(|id| registry.iter().position(|r| r == id).unwrap_or(usize::MAX));
    let mut newcomers = newcomers.into_iter();
    let mut out: Vec<&str> = Vec::with_capacity(wanted.len());
    for id in before {
        if wanted.contains(id) {
            out.push(id);
        } else if let Some(next) = newcomers.next() {
            out.push(next);
        }
    }
    out.extend(newcomers);
    out.into_iter().map(str::to_owned).collect()
}

/// The tile that takes focus when the tile that had it is gone (#619), as an index into the tiles in visual order: the roving tile
/// if it is shown, else the tile now at its old visual place `place` (the last tile when the grid is shorter now); `None` for an
/// empty grid.
#[must_use]
pub fn restore_target(roving: Option<&str>, place: usize, shown: &[String]) -> Option<usize> {
    let last = shown.len().checked_sub(1)?;
    Some(
        roving
            .and_then(|id| shown.iter().position(|x| x == id))
            .unwrap_or_else(|| place.min(last)),
    )
}

/// The one tile link in the page's tab order (a roving tabindex, #619), as an index into the tiles in visual order: the tile that
/// holds the roving place if it is shown, else the first visual tile; `None` for an empty grid.
#[must_use]
pub fn tab_stop(roving: Option<&str>, shown: &[String]) -> Option<usize> {
    if shown.is_empty() {
        return None;
    }
    Some(
        roving
            .and_then(|id| shown.iter().position(|x| x == id))
            .unwrap_or(0),
    )
}

/// How long keyboard mode lasts without a key down, milliseconds (#706). The keyboard pin (#619) keeps a focused tile shown
/// against motion; on a wall display or kiosk (a one-tile phone layout) one Tab and no one at the keys would hide the camera that
/// has motion for good. Chosen over "never push out a tile with active motion": it is one comparison, it needs no rule for the
/// order of tiles with motion, and a person who walks away loses nothing (focus moves to the tile now at the place).
pub const KEYBOARD_IDLE_MS: i64 = 60_000;

/// Whether the last key down, at `last_key_ms`, is recent enough at `now_ms` for keyboard mode to count (#706). A clock that went
/// backwards counts as recent (a key just pressed), never as expired.
#[must_use]
pub fn keyboard_fresh(last_key_ms: i64, now_ms: i64) -> bool {
    now_ms.saturating_sub(last_key_ms) < KEYBOARD_IDLE_MS
}

/// Whether a pointer event of `pointer_id` is of the press that `pressed` records, as `(pointer id, button)` (#734). A press is
/// ended only by its own pointer: a pen hovering, or a touch cancelled, while a mouse button is held says nothing about it. With no
/// press recorded (a key down cleared it, or the press was never seen) every pointer's event counts, as before.
#[must_use]
pub fn press_is_of(pressed: Option<(i32, i16)>, pointer_id: i32) -> bool {
    pressed.is_none_or(|(id, _)| id == pointer_id)
}

/// Whether a `click` is the keyboard's or a script's, not a pointer's (#706): `detail` 0 (Chromium: Enter on a link, Enter or
/// Space on a button, `click()`), or a `pointerType` of `""` (the standard's mark of a click with no pointer behind it, which
/// engines that give a keyboard click a `detail` of 1 still set). `pointer_type` is `None` where the event is no `PointerEvent`.
#[must_use]
pub fn click_is_keyboard(detail: i32, pointer_type: Option<&str>) -> bool {
    detail == 0 || pointer_type == Some("")
}

/// Where focus goes from visual place `at` of `count` tiles in a grid `columns` wide for `key`, or `None` when the browser's own
/// handling stands: `Tab` past either end leaves the grid, and an arrow with nowhere to go is not taken. Only `Tab` reads `shift`.
/// Down onto a short last row lands on its last tile.
#[must_use]
pub fn focus_step(
    key: FocusKey,
    shift: bool,
    at: usize,
    count: usize,
    columns: usize,
) -> Option<usize> {
    let last = count.checked_sub(1)?;
    if at > last {
        return None;
    }
    let columns = columns.max(1);
    let to = match key {
        FocusKey::Tab if shift => at.checked_sub(1)?,
        FocusKey::Tab | FocusKey::Right => at.saturating_add(1),
        FocusKey::Left => at.checked_sub(1)?,
        FocusKey::Down => {
            if at == last || at.checked_div(columns) == last.checked_div(columns) {
                return None;
            }
            at.saturating_add(columns).min(last)
        }
        FocusKey::Up => at.checked_sub(columns)?,
        FocusKey::Home => 0,
        FocusKey::End => last,
    };
    (to <= last && to != at).then_some(to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_offline_tile_holds_no_request_and_an_idle_one_follows_the_pure_rule() {
        let offline = TileState::Offline {
            reason: OfflineReason::Timeout,
            since_ms: 1,
        };
        for in_view in [false, true] {
            for visible in [false, true] {
                for covered in [false, true] {
                    let want = in_view && visible && !covered;
                    assert_eq!(
                        tile_streams(in_view, visible, covered, &TileState::Idle),
                        want
                    );
                    assert!(!tile_streams(in_view, visible, covered, &offline));
                }
            }
        }
    }

    #[test]
    fn a_tile_asks_for_the_sub_stream_or_for_main_keyframes() {
        assert_eq!(
            tile_profile(true),
            Profile {
                stream: Role::Sub,
                mode: Mode::All
            }
        );
        assert_eq!(
            tile_profile(false),
            Profile {
                stream: Role::Main,
                mode: Mode::Keyframes
            }
        );
    }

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
            event_source: crate::api::types::EventSourceState::None,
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
    fn unsupervised_and_streaming_are_idle_and_degraded_is_not() {
        assert_eq!(tile_state(None), TileState::Idle);
        // A streaming camera is idle even with attempts and a failure on record (it recovered).
        let mut c = conn(ConnectionState::Streaming, 5);
        c.last_failure = Some(failure(FailureKind::Auth, 9));
        assert_eq!(tile_state(Some(&c)), TileState::Idle);
        // Degraded is the longest outage, never idle.
        let mut c = conn(ConnectionState::Degraded, 0);
        c.error_kind = Some(FailureKind::Auth);
        assert_eq!(tile_state(Some(&c)).attribute(), "offline");
    }

    #[test]
    fn backoff_is_offline_with_reason_and_time() {
        // Only data the server sends: a backoff carries no error_kind, only the last failure.
        let mut c = conn(ConnectionState::Backoff, 2);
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
        let mut c = conn(ConnectionState::Degraded, 1);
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
        c.last_failure = Some(failure(FailureKind::Protocol, 1_000));
        assert!(matches!(
            tile_state(Some(&c)),
            TileState::Offline {
                reason: OfflineReason::Protocol,
                since_ms: 1_000
            }
        ));
    }

    #[test]
    fn the_offline_line_says_what_the_data_says() {
        let now = 100_000_000;
        // Repeated failures: only the latest counts, and the text never claims how long the outage lasts.
        let mut c = conn(ConnectionState::Degraded, 9);
        c.last_failure = Some(failure(FailureKind::Timeout, now - 3 * 3_600_000));
        assert_eq!(offline_time_text(&c, now), "last failed 3 h ago");
        c.last_failure = Some(failure(FailureKind::Timeout, now - 120_000));
        assert_eq!(offline_time_text(&c, now), "last failed 2 min ago");
        // No failure on record: the start of the state, worded as such.
        c.last_failure = None;
        c.since = now - 5 * 60_000;
        assert_eq!(offline_time_text(&c, now), "state changed 5 min ago");
        assert!(!offline_time_text(&c, now).contains("for "));
    }

    #[test]
    fn the_stale_text_and_the_refresh_guard() {
        assert_eq!(
            stale_text(0, 90_000),
            "Not updated for 1 min; showing the last list."
        );
        assert!(may_start_refresh(None, 5));
        assert!(!may_start_refresh(Some(1_000), 1_000));
        assert!(!may_start_refresh(
            Some(1_000),
            1_000 + REFRESH_STALL_MS - 1
        ));
        assert!(may_start_refresh(Some(1_000), 1_000 + REFRESH_STALL_MS));
        // A clock that went back never wedges the guard open forever, nor panics.
        assert!(!may_start_refresh(Some(i64::MAX), i64::MIN));
        assert!(may_start_refresh(Some(i64::MIN), i64::MAX));
    }

    #[test]
    fn duplicate_ids_are_dropped_first_wins() {
        let mut second = cam("a");
        second.display_name = "second".to_owned();
        let got = dedupe_by_id(vec![cam("a"), cam("b"), second, cam("b")]);
        let names: Vec<&str> = got.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(names, ["a", "b"]);
        assert_eq!(got[0].display_name, "Camera a");
        assert_eq!(dedupe_by_id(Vec::new()).len(), 0);
    }

    #[test]
    fn the_notice_follows_the_load_state() {
        assert_eq!(Notice::of(Load::Loading, true), Notice::Loading);
        assert_eq!(Notice::of(Load::Loading, false), Notice::Loading);
        assert_eq!(Notice::of(Load::Failed, true), Notice::Error);
        assert_eq!(Notice::of(Load::Ready, true), Notice::Empty);
        assert_eq!(Notice::of(Load::Ready, false), Notice::None);
        assert_eq!(Notice::None.text(), "");
        let mut attrs =
            [Notice::None, Notice::Loading, Notice::Error, Notice::Empty].map(Notice::attribute);
        attrs.sort_unstable();
        assert_eq!(attrs, ["empty", "error", "loading", "none"]);
        for n in [Notice::Loading, Notice::Error, Notice::Empty] {
            assert_ne!(n.text(), "");
        }
    }

    #[test]
    fn flags_are_always_spelled_out() {
        assert_eq!(flag(true), "true");
        assert_eq!(flag(false), "false");
    }

    #[test]
    fn every_failure_kind_has_distinct_text_and_attribute() {
        let all = [
            FailureKind::Timeout,
            FailureKind::Refused,
            FailureKind::Auth,
            FailureKind::Protocol,
            FailureKind::Denied,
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
            assert_eq!(list.len(), 7);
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
        // The server's defaults, until the preferences arrive: ten minutes, twice real time.
        assert_eq!((d.recent_window_ms, d.recap_speed), (600_000, 2));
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
        assert_eq!((g.recent_window_ms, g.recap_speed), (600_000, 2));
        let tuned = Preferences {
            recap_speed: 5,
            recent_motion_minutes: 45,
            ..p
        };
        let g = GridPrefs::from_preferences(&tuned);
        assert_eq!((g.recent_window_ms, g.recap_speed), (45 * 60_000, 5));
        let zero = Preferences {
            grid_max: 0,
            tile_min_height: 0,
            tile_min_width: 0,
            recap_speed: 0,
            recent_motion_minutes: 0,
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

    fn id_list(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn the_tab_stop_is_the_roving_tile_when_shown_else_the_first_visual_one() {
        let shown = id_list(&["b", "a", "c"]);
        assert_eq!(tab_stop(None, &shown), Some(0));
        assert_eq!(tab_stop(Some("c"), &shown), Some(2));
        assert_eq!(tab_stop(Some("b"), &shown), Some(0));
        // A tile that is no longer shown (the grid shrank, the camera is gone) leaves the first visual tile the stop.
        assert_eq!(tab_stop(Some("gone"), &shown), Some(0));
        assert_eq!(tab_stop(None, &[]), None);
        assert_eq!(tab_stop(Some("a"), &[]), None);
    }

    #[test]
    fn a_gone_tile_hands_focus_to_the_tile_at_its_old_place() {
        let shown = id_list(&["b", "a", "c"]);
        assert_eq!(
            restore_target(Some("c"), 0, &shown),
            Some(2),
            "a shown roving tile keeps focus"
        );
        assert_eq!(
            restore_target(Some("gone"), 1, &shown),
            Some(1),
            "else the old place"
        );
        assert_eq!(restore_target(None, 2, &shown), Some(2));
        assert_eq!(
            restore_target(Some("gone"), 9, &shown),
            Some(2),
            "past the end: the last tile"
        );
        assert_eq!(restore_target(Some("gone"), 0, &[]), None);
        assert_eq!(restore_target(None, 0, &[]), None);
    }

    #[test]
    fn keys_move_focus_in_visual_order_and_leave_the_edges_to_the_browser() {
        use FocusKey::*;
        // Three columns, seven tiles: rows of 3, 3, 1.
        let step = |key, shift, at| focus_step(key, shift, at, 7, 3);
        assert_eq!(step(Tab, false, 0), Some(1));
        assert_eq!(step(Tab, false, 5), Some(6));
        assert_eq!(
            step(Tab, false, 6),
            None,
            "Tab from the last tile leaves the grid"
        );
        assert_eq!(step(Tab, true, 6), Some(5));
        assert_eq!(step(Tab, true, 1), Some(0));
        assert_eq!(
            step(Tab, true, 0),
            None,
            "Shift+Tab from the first tile leaves the grid"
        );
        assert_eq!(step(Right, false, 2), Some(3));
        assert_eq!(step(Right, false, 6), None);
        assert_eq!(step(Left, false, 3), Some(2));
        assert_eq!(step(Left, false, 0), None);
        assert_eq!(step(Down, false, 0), Some(3));
        assert_eq!(
            step(Down, false, 4),
            Some(7 - 1),
            "a short last row: the last tile"
        );
        assert_eq!(step(Down, false, 6), None);
        assert_eq!(step(Up, false, 3), Some(0));
        assert_eq!(step(Up, false, 2), None);
        assert_eq!(step(Home, false, 4), Some(0));
        assert_eq!(step(Home, false, 0), None);
        assert_eq!(step(End, false, 2), Some(6));
        assert_eq!(step(End, false, 6), None);
        // `focus_step` reads Shift for Tab only; whether the grid takes a shifted arrow is `taken_with_shift`.
        assert_eq!(step(Right, true, 2), Some(3));
        for key in [Right, Left, Down, Up, Home, End] {
            assert!(
                key.taken_with_shift(false) && !key.taken_with_shift(true),
                "{key:?}"
            );
        }
        assert!(Tab.taken_with_shift(false) && Tab.taken_with_shift(true));
    }

    #[test]
    fn focus_steps_are_total_over_degenerate_grids() {
        use FocusKey::*;
        for key in [Tab, Right, Left, Down, Up, Home, End] {
            for shift in [false, true] {
                for count in 0..6 {
                    for columns in 0..6 {
                        for at in 0..8 {
                            let got = focus_step(key, shift, at, count, columns);
                            if let Some(i) = got {
                                assert!(
                                    i < count && i != at,
                                    "{key:?} {shift} {at} {count} {columns}"
                                );
                            }
                        }
                    }
                }
            }
        }
        // A grid reporting no columns moves down by one, not by zero.
        assert_eq!(focus_step(Down, false, 0, 3, 0), Some(1));
    }

    #[test]
    fn the_key_names_are_the_dom_ones() {
        assert_eq!(FocusKey::from_key("Tab"), Some(FocusKey::Tab));
        assert_eq!(FocusKey::from_key("ArrowRight"), Some(FocusKey::Right));
        assert_eq!(FocusKey::from_key("ArrowLeft"), Some(FocusKey::Left));
        assert_eq!(FocusKey::from_key("ArrowDown"), Some(FocusKey::Down));
        assert_eq!(FocusKey::from_key("ArrowUp"), Some(FocusKey::Up));
        assert_eq!(FocusKey::from_key("Home"), Some(FocusKey::Home));
        assert_eq!(FocusKey::from_key("End"), Some(FocusKey::End));
        assert_eq!(FocusKey::from_key("Enter"), None);
        assert_eq!(FocusKey::from_key("tab"), None);
        assert_eq!(FocusKey::from_key(""), None);
    }

    #[test]
    fn keyboard_mode_expires_after_the_idle_limit_and_not_before() {
        assert!(keyboard_fresh(1_000, 1_000));
        assert!(keyboard_fresh(1_000, 1_000 + KEYBOARD_IDLE_MS - 1));
        assert!(!keyboard_fresh(1_000, 1_000 + KEYBOARD_IDLE_MS));
        assert!(!keyboard_fresh(0, i64::MAX));
        // A clock that went back, or that saturates, never expires the mode.
        assert!(keyboard_fresh(5_000, 1_000));
        assert!(keyboard_fresh(i64::MAX, i64::MIN));
    }

    #[test]
    fn a_press_is_ended_only_by_its_own_pointer() {
        // A mouse (id 1) holds the right button.
        let held = Some((1, 2));
        assert!(press_is_of(held, 1));
        assert!(!press_is_of(held, 2), "a pen's event is not the mouse's");
        assert!(!press_is_of(held, 0));
        assert!(!press_is_of(held, i32::MAX));
        // With no press recorded every pointer's event counts, as before.
        assert!(press_is_of(None, 1));
        assert!(press_is_of(None, i32::MIN));
    }

    #[test]
    fn only_a_click_with_no_pointer_behind_it_is_the_keyboards() {
        assert!(click_is_keyboard(0, None));
        assert!(click_is_keyboard(0, Some("mouse")));
        assert!(click_is_keyboard(1, Some("")));
        assert!(!click_is_keyboard(1, Some("mouse")));
        assert!(!click_is_keyboard(1, Some("touch")));
        assert!(!click_is_keyboard(2, Some("pen")));
        assert!(!click_is_keyboard(1, None));
    }

    #[test]
    fn dom_slots_with_nothing_before_is_the_registry_order() {
        let registry = ids(&["a", "b", "c", "d"]);
        assert_eq!(
            dom_slots(&[], &ids(&["c", "a"]), &registry),
            ids(&["a", "c"])
        );
        assert_eq!(dom_slots(&[], &[], &registry), Vec::<String>::new());
    }

    #[test]
    fn dom_slots_keeps_a_staying_tile_at_its_index() {
        // The #731 case: [sub, main] shown, motion on yard shows [yard, main]; main must stay at index 1.
        let registry = ids(&["sub", "main", "yard"]);
        let got = dom_slots(&ids(&["sub", "main"]), &ids(&["yard", "main"]), &registry);
        assert_eq!(got, ids(&["yard", "main"]));
        let got = dom_slots(&ids(&["sub", "main"]), &ids(&["yard", "sub"]), &registry);
        assert_eq!(got, ids(&["sub", "yard"]));
    }

    #[test]
    fn dom_slots_moves_no_staying_tile_over_every_transition_up_to_five() {
        let registry = ids(&["a", "b", "c", "d", "e"]);
        let sets = |n: usize| -> Vec<Vec<String>> {
            (0_u32..32)
                .filter(|mask| usize::try_from(mask.count_ones()) == Ok(n))
                .map(|mask| {
                    registry
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| (mask >> i) & 1 == 1)
                        .map(|(_, id)| id.clone())
                        .collect()
                })
                .collect()
        };
        let mut checked = 0_u32;
        for n in 0..=5 {
            for m in 0..=5 {
                for old in sets(n) {
                    for new in sets(m) {
                        let mut reversed = new.clone();
                        reversed.reverse();
                        for shown in [&new, &reversed] {
                            let got = dom_slots(&old, shown, &registry);
                            let (mut a, mut b) = (got.clone(), new.clone());
                            a.sort();
                            b.sort();
                            assert_eq!(a, b, "exactly the shown tiles: {old:?} -> {new:?}");
                            // The tachys no-move condition: a stayer at old index j lands at j minus the gone-and-not-replaced
                            // ids before j. Replacements are the first `min(gone, newcomers)` gone ids.
                            let gone: Vec<usize> = old
                                .iter()
                                .enumerate()
                                .filter(|(_, id)| !new.contains(id))
                                .map(|(j, _)| j)
                                .collect();
                            let added = new.iter().filter(|id| !old.contains(id)).count();
                            let dropped: Vec<usize> = gone.iter().skip(added).copied().collect();
                            for (j, id) in old.iter().enumerate() {
                                if new.contains(id) {
                                    let want = j - dropped.iter().filter(|d| **d < j).count();
                                    assert_eq!(
                                        got.get(want),
                                        Some(id),
                                        "{id} moved: {old:?} -> {shown:?} gave {got:?}"
                                    );
                                }
                            }
                            checked += 1;
                        }
                    }
                }
            }
        }
        assert!(checked > 1000, "the enumeration ran: {checked}");
    }

    #[test]
    fn dom_slots_closes_the_gap_of_a_removed_tile_and_ignores_duplicates() {
        let registry = ids(&["a", "b", "c"]);
        assert_eq!(
            dom_slots(&ids(&["a", "b", "c"]), &ids(&["a", "c"]), &registry),
            ids(&["a", "c"])
        );
        // Newcomers take the freed slots, and the slots after them, in registry order whatever the order of `shown`.
        let registry = ids(&["a", "b", "c", "d"]);
        assert_eq!(
            dom_slots(&ids(&["a", "b"]), &ids(&["d", "c"]), &registry),
            ids(&["c", "d"])
        );
        assert_eq!(
            dom_slots(&ids(&["a"]), &ids(&["d", "c", "a"]), &registry),
            ids(&["a", "c", "d"])
        );
        let registry = ids(&["a", "b", "c"]);
        // A duplicate in either list never duplicates or drops a tile.
        assert_eq!(
            dom_slots(&ids(&["a", "a"]), &ids(&["a", "a", "b"]), &registry),
            ids(&["a", "b"])
        );
    }
}
