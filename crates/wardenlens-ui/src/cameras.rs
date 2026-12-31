//! The pure half of the Cameras page (task #780): what the page says about each camera of the camera list, and the element
//! hooks the browser tests drive.
//!
//! No browser type, so the native tests run exactly the code the page runs (`cameras_page.rs`). The camera list carries each
//! camera's network host and stream paths. A [`Row`] has neither, and the page keeps only rows, so it cannot draw them.

use crate::api::types::{CameraDto, ConnectionDto, ConnectionState, EventSourceState, StreamsDto};
use crate::recent::start_text;
use crate::routes::{archive_path, filter_path, fullscreen_path};
use crate::tiles::{Notice, OfflineReason, dedupe_by_id, offline_duration};
use crate::timeline::rfc3339;

/// Element ids and `data-` hooks of the Cameras page that browser tests drive. A rename is a breaking change for those tests.
pub mod hooks {
    /// The page `<section>`.
    pub const PAGE: &str = "cameras-page";
    /// The notice: always present, `hidden` while there is nothing to say. Carries `data-notice` (`none`, `loading`, `error`
    /// or `empty`).
    pub const NOTICE: &str = "cameras-notice";
    /// The retry button, present only while the notice is `error`.
    pub const RETRY: &str = "cameras-retry";
    /// The command that adds a camera, present only while the notice is `empty`.
    pub const ADD_COMMAND: &str = "cameras-add-command";
    /// The time the list was read, present only while cameras are shown.
    pub const AS_OF: &str = "cameras-as-of";
    /// The list. Each `li` carries `data-camera-id`, `data-connection` (`streaming`, `connecting`, `backoff`, `degraded` or
    /// `unknown`) and `data-event-source` (`configured` or `none`).
    pub const LIST: &str = "cameras-list";
    /// `data-hook` of the label of a camera without an event source.
    pub const HOOK_NO_EVENTS: &str = "camera-no-events";
    /// `data-hook` of the link to the camera's live view.
    pub const HOOK_LIVE: &str = "camera-live";
    /// `data-hook` of the link to the camera's archive.
    pub const HOOK_ARCHIVE: &str = "camera-archive";
    /// `data-hook` of the link to the page with the camera's false-alarm filter.
    pub const HOOK_FILTER: &str = "camera-filter";
}

/// The command that adds a camera, with every option it requires.
pub const ADD_COMMAND: &str =
    "wardenlens camera add --id <id> --host <address> --model <vendor>/<model> --username <user>";

/// Why the list may be empty. The API lists the cameras the service set up when it started and does not say whether others are
/// registered or were left out, so this names every case and claims none.
pub const EMPTY_WHY: &str = "The service reads its cameras when it starts. A camera added since then, or one that could not be set up at the start, is not in this list; the service log names the ones left out.";

/// What follows [`ADD_COMMAND`]: the service reads its cameras only when it starts.
pub const AFTER_ADD: &str = ", then restart the service and reload this page.";

/// The label of a camera without an event source. It names no cause beyond the missing driver, so it is true both for a model
/// whose events use a channel Wardenlens does not read yet and for a model with no catalogue entry.
pub const NO_EVENTS: &str = "No motion events yet: Wardenlens has no event driver for this model.";

/// The text of the page's notice.
#[must_use]
pub const fn notice_text(notice: Notice) -> &'static str {
    match notice {
        Notice::Empty => "No cameras to show",
        other => other.text(),
    }
}

/// What the page shows of one camera. It has no host and no stream path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The camera id.
    pub id: String,
    /// The display name.
    pub name: String,
    /// `<vendor>/<model>`, as the catalogue and the command line write it.
    pub model: String,
    /// Which streams the camera has.
    pub streams: &'static str,
    /// The `data-connection` value.
    pub connection: &'static str,
    /// The connection state in words, with the failure kind when it is degraded.
    pub connection_text: String,
    /// Since when it is in that state; `None` when the server reports no connection.
    pub since: Option<String>,
    /// Whether the service has an event source for it.
    pub event_source: EventSourceState,
    /// The address of its live view; `None` when its id is not a path segment.
    pub live: Option<String>,
    /// The address of its archive; `None` when its id is not a path segment.
    pub archive: Option<String>,
    /// The address of the page with its false-alarm filter; `None` when its id is not a path segment.
    pub filter: Option<String>,
}

impl Row {
    fn new(camera: CameraDto, now_ms: i64) -> Self {
        let connection = camera.connection.as_ref();
        Self {
            live: fullscreen_path(&camera.id),
            archive: archive_path(&camera.id),
            filter: filter_path(&camera.id),
            model: format!("{}/{}", camera.model.vendor, camera.model.model),
            streams: streams_text(&camera.streams),
            connection: connection.map_or("unknown", |c| state_attribute(c.state)),
            connection_text: connection_text(connection),
            since: connection.map(|c| since_text(c.since, now_ms)),
            event_source: camera.event_source,
            id: camera.id,
            name: camera.display_name,
        }
    }

    /// The label about missing events: present exactly when the camera has no event source.
    #[must_use]
    pub const fn no_events(&self) -> Option<&'static str> {
        match self.event_source {
            EventSourceState::Configured => None,
            EventSourceState::None => Some(NO_EVENTS),
        }
    }

    /// The `data-event-source` value.
    #[must_use]
    pub const fn event_source_attribute(&self) -> &'static str {
        match self.event_source {
            EventSourceState::Configured => "configured",
            EventSourceState::None => "none",
        }
    }
}

/// The rows of the camera list, in the server's order, at the time `now_ms`. An id the list repeats is shown once.
#[must_use]
pub fn rows(cameras: Vec<CameraDto>, now_ms: i64) -> Vec<Row> {
    dedupe_by_id(cameras)
        .into_iter()
        .map(|camera| Row::new(camera, now_ms))
        .collect()
}

/// Which streams there are. The paths are not shown.
const fn streams_text(streams: &StreamsDto) -> &'static str {
    if streams.sub.is_some() {
        "Main and sub"
    } else {
        "Main only"
    }
}

const fn state_attribute(state: ConnectionState) -> &'static str {
    match state {
        ConnectionState::Streaming => "streaming",
        ConnectionState::Connecting => "connecting",
        ConnectionState::Backoff => "backoff",
        ConnectionState::Degraded => "degraded",
    }
}

/// The connection in words. No connection is said as such: the camera may be up or down.
fn connection_text(connection: Option<&ConnectionDto>) -> String {
    let Some(c) = connection else {
        return "Not known: the server reports no connection yet".to_owned();
    };
    match c.state {
        ConnectionState::Streaming => "Streaming".to_owned(),
        ConnectionState::Connecting => "Connecting".to_owned(),
        ConnectionState::Backoff => "Waiting to retry".to_owned(),
        ConnectionState::Degraded => format!(
            "Degraded: {}",
            c.error_kind
                .map_or("no cause reported", |kind| OfflineReason::from(kind).text())
        ),
    }
}

/// `2026-01-15 11:57:00 UTC (3 min)`, or `unknown time` for a time outside the dates the UI can write.
fn since_text(since_ms: i64, now_ms: i64) -> String {
    let start = start_text(since_ms);
    if rfc3339(since_ms).is_none() {
        return start;
    }
    format!("{start} ({})", offline_duration(since_ms, now_ms))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "cameras_tests.rs"]
mod tests;
