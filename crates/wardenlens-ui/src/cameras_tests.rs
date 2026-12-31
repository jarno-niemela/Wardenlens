//! Tests of the pure half of the Cameras page. Synthetic cameras only.

use super::*;
use crate::api::types::{CameraList, FailureKind, LastFailureDto, ModelDto};
use crate::tiles::Load;

/// 2026-01-15T12:00:00Z.
const NOW: i64 = 1_768_478_400_000;
/// A host no other text of a test camera contains.
const SENTINEL_HOST: &str = "sentinel-host-780.invalid";

fn cam(id: &str) -> CameraDto {
    CameraDto {
        id: id.to_owned(),
        display_name: format!("Camera {id}"),
        model: ModelDto {
            vendor: "acme".to_owned(),
            model: "m1".to_owned(),
        },
        host: SENTINEL_HOST.to_owned(),
        streams: StreamsDto {
            main: format!("rtsp://{SENTINEL_HOST}/main"),
            sub: Some(format!("rtsp://{SENTINEL_HOST}/sub")),
        },
        allow_basic_auth: false,
        event_source: EventSourceState::Configured,
        connection: None,
    }
}

fn connection(state: ConnectionState, error_kind: Option<FailureKind>) -> ConnectionDto {
    ConnectionDto {
        state,
        since: NOW - 180_000,
        attempts: 3,
        error_kind,
        last_failure: Some(LastFailureDto {
            kind: FailureKind::Other,
            at: NOW - 60_000,
        }),
    }
}

fn row(camera: CameraDto) -> Row {
    let mut all = rows(vec![camera], NOW);
    assert_eq!(all.len(), 1);
    all.remove(0)
}

#[test]
fn rows_keep_the_servers_order_and_show_a_repeated_id_once() {
    let list = ["c", "a", "b", "a"].map(cam).to_vec();
    let ids: Vec<String> = rows(list, NOW).into_iter().map(|r| r.id).collect();
    assert_eq!(ids, ["c", "a", "b"]);
    assert_eq!(rows(Vec::new(), NOW), []);
}

#[test]
fn a_row_shows_the_name_the_model_and_which_streams_there_are() {
    let mut camera = cam("cam-a");
    let both = row(camera.clone());
    assert_eq!(both.name, "Camera cam-a");
    assert_eq!(both.model, "acme/m1");
    assert_eq!(both.streams, "Main and sub");
    camera.streams.sub = None;
    assert_eq!(row(camera).streams, "Main only");
}

#[test]
fn every_connection_state_is_worded_and_only_a_degraded_one_names_the_failure() {
    use ConnectionState::{Backoff, Connecting, Degraded, Streaming};
    let table = [
        (Streaming, None, "streaming", "Streaming"),
        (Connecting, None, "connecting", "Connecting"),
        (Backoff, None, "backoff", "Waiting to retry"),
        (Degraded, None, "degraded", "Degraded: no cause reported"),
        (
            Degraded,
            Some(FailureKind::Timeout),
            "degraded",
            "Degraded: Timed out",
        ),
        (
            Degraded,
            Some(FailureKind::Refused),
            "degraded",
            "Degraded: Connection refused",
        ),
        (
            Degraded,
            Some(FailureKind::Auth),
            "degraded",
            "Degraded: Authentication failed",
        ),
        (
            Degraded,
            Some(FailureKind::Protocol),
            "degraded",
            "Degraded: Protocol error",
        ),
        (
            Degraded,
            Some(FailureKind::Other),
            "degraded",
            "Degraded: Connection failed",
        ),
    ];
    for (state, kind, attribute, text) in table {
        let mut camera = cam("cam-a");
        camera.connection = Some(connection(state, kind));
        let row = row(camera);
        assert_eq!(
            (row.connection, row.connection_text.as_str()),
            (attribute, text)
        );
        assert_eq!(
            row.since.as_deref(),
            Some("2026-01-15 11:57:00 UTC (3 min)")
        );
    }
}

#[test]
fn no_connection_is_said_as_such_with_no_time() {
    let row = row(cam("cam-a"));
    assert_eq!(row.connection, "unknown");
    assert_eq!(
        row.connection_text,
        "Not known: the server reports no connection yet"
    );
    assert_eq!(row.since, None);
}

#[test]
fn an_impossible_or_future_time_is_not_given_a_false_age() {
    assert_eq!(since_text(i64::MIN, NOW), "unknown time");
    assert_eq!(since_text(i64::MAX, NOW), "unknown time");
    // The server's clock is a second ahead of the browser's.
    assert_eq!(
        since_text(NOW + 1_000, NOW),
        "2026-01-15 12:00:01 UTC (under a minute)"
    );
}

#[test]
fn only_a_camera_without_an_event_source_is_labelled() {
    let mut camera = cam("cam-a");
    let with = row(camera.clone());
    assert_eq!(
        (with.no_events(), with.event_source_attribute()),
        (None, "configured")
    );
    camera.event_source = EventSourceState::None;
    let without = row(camera);
    assert_eq!(
        without.no_events(),
        Some("No motion events yet: Wardenlens has no event driver for this model.")
    );
    assert_eq!(without.event_source_attribute(), "none");
}

#[test]
fn the_links_name_the_camera_and_an_id_that_is_no_segment_has_none() {
    let good = row(cam("cam-a"));
    assert_eq!(good.live.as_deref(), Some("/live/cam-a"));
    assert_eq!(good.archive.as_deref(), Some("/archive/cam-a"));
    assert_eq!(good.filter.as_deref(), Some("/cameras/cam-a/filter"));
    for id in ["", "..", "a/b", "a b", "a?t=1", "a#b"] {
        let bad = row(cam(id));
        let links = (bad.live, bad.archive, bad.filter);
        assert_eq!(links, (None, None, None), "{id:?}");
    }
}

/// Everything the page has to draw from is a `Row`, so a row without the host is a page without it.
#[test]
fn a_row_holds_neither_the_host_nor_a_stream_path() {
    let body = format!(
        r#"{{"cameras":[{{"id":"cam-a","display_name":"Front","model":{{"vendor":"acme","model":"m1"}},"host":"{SENTINEL_HOST}","streams":{{"main":"/{SENTINEL_HOST}/main","sub":"/{SENTINEL_HOST}/sub"}},"allow_basic_auth":false,"event_source":"none","connection":{{"state":"degraded","since":{NOW},"attempts":1,"error_kind":"auth"}}}}]}}"#
    );
    let list: CameraList = serde_json::from_str(&body).expect("the route's shape");
    assert!(
        format!("{list:?}").contains(SENTINEL_HOST),
        "the list has it"
    );
    let rows = rows(list.cameras, NOW);
    assert_eq!(rows.len(), 1);
    assert!(!format!("{rows:?}").contains("sentinel"), "{rows:?}");
}

#[test]
fn the_notice_says_what_happened_and_the_empty_one_claims_no_cause() {
    let text = |load, empty| notice_text(Notice::of(load, empty));
    assert_eq!(text(Load::Ready, true), "No cameras to show");
    assert_eq!(text(Load::Ready, false), "");
    assert_eq!(text(Load::Failed, true), "Could not read the cameras.");
    assert_eq!(text(Load::Loading, true), "Loading cameras\u{2026}");
}

#[test]
fn the_add_command_names_every_required_option() {
    for option in ["camera add", "--id", "--host", "--model", "--username"] {
        assert!(ADD_COMMAND.contains(option), "{option}");
    }
}

#[test]
fn the_empty_state_names_the_restart_and_the_cameras_left_out_at_start_up() {
    assert!(AFTER_ADD.contains("restart the service"), "{AFTER_ADD}");
    assert!(
        EMPTY_WHY.contains("reads its cameras when it starts")
            && EMPTY_WHY.contains("could not be set up"),
        "{EMPTY_WHY}"
    );
}
