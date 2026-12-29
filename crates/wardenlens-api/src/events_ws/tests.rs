//! Tests of the event socket without a socket: the pure parts (messages, frames, liveness, caps,
//! the hub's diff) and the whole session loop over a channel-backed [`Wire`] with a paused clock.
//! The same socket over a real accept loop is tested in `wardenlens-cli` (#300).
#![expect(clippy::too_many_lines, reason = "test code")]

use std::collections::HashMap;
use std::future::Future;
use std::num::NonZeroU16;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, close_code};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use wardenlens_core::camera::{
    Camera, CameraDirectory, CameraId, CameraStatus, DirectoryError, DisplayName, Host, LinkState,
    LinkStatus, ModelRef, RtspPath, StreamSet,
};
use wardenlens_core::connection::FailureKind;
use wardenlens_core::events::{
    Change, EndReason, Event, EventEnd, EventId, EventKind, EventParts, EventSource, EventSources,
};
use wardenlens_core::storage::{
    ArchiveCondition, ArchiveUnavailableCause, MinFreePercent, StorageSnapshot, StorageStatus,
    StorageStatusError, TickErrorKind, TierStatus, VolumeSpace, VolumeStatus,
};
use wardenlens_core::time::{Clock, Timestamp, UnixMs};
use wardenlens_core::user::UserId;

use super::EventSocketSettings;
use super::frame::{Inbound, MAX_INBOUND_BYTES, classify, error_close};
use super::hub::{CameraView, DEFAULT_FEED_CAPACITY, Hub, HubState, POLL_EVERY, StorageView};
use super::liveness::{Action, Liveness, PING_EVERY, PONG_WITHIN};
use super::message::{
    ArchiveAlert, CameraHealth, CameraState, ChangeDto, EncodeError, MAX_OUTBOUND_BYTES, Outbound,
    ResyncReason, StorageAlert, TierAlert, encode, epoch_text,
};
use super::session::{CLOSE_WAIT, SEND_TIMEOUT, SNAPSHOT_PART, Wire, run};
use super::shutdown::{ShutdownSignal, shutdown_channel};
use super::slots::{Refusal, Slots};
use crate::auth::Principal;
use crate::cameras::{CameraPorts, FailureKindDto};
use crate::events::EventDto;
use crate::revalidation::Revalidation;
use crate::revalidation::{CheckError, Credential, Revalidate, Verdict};
use crate::storage::{ArchiveStateDto, TickErrorDto, UnavailableCauseDto};

// ---- messages -------------------------------------------------------------------------------

fn camera_health(snapshot: bool, state: CameraState) -> CameraHealth {
    CameraHealth {
        snapshot,
        camera: "cam-a".to_owned(),
        state,
        since: Some(1_700_000_000_123),
        error_kind: None,
        attempts: Some(0),
    }
}

fn tier(below: Option<bool>, free: Option<u8>, min: Option<u8>) -> TierAlert {
    TierAlert {
        below_floor: below,
        free_percent: free,
        min_free_percent: min,
    }
}

fn storage_view(hot_below: bool) -> StorageView {
    StorageView {
        hot: tier(Some(hot_below), Some(40), Some(25)),
        archive: ArchiveAlert {
            tier: tier(Some(false), Some(80), Some(25)),
            state: ArchiveStateDto::Available,
            unavailable_cause: None,
        },
        last_error: None,
    }
}

#[test]
fn every_outbound_message_has_the_documented_wire_form() {
    let rows: Vec<(Outbound, &str)> = vec![
        (
            Outbound::Hello {
                epoch: "9f3a6c2e41d07b58".to_owned(),
                server_time: 1_764_410_000_123,
            },
            r#"{"v":1,"type":"hello","epoch":"9f3a6c2e41d07b58","server_time":1764410000123}"#,
        ),
        (
            Outbound::Resync {
                reason: ResyncReason::Lagged,
            },
            r#"{"v":1,"type":"resync","reason":"lagged"}"#,
        ),
        (
            Outbound::CameraHealth(camera_health(false, CameraState::Streaming)),
            r#"{"v":1,"type":"camera_health","snapshot":false,"camera":"cam-a","state":"streaming","since":1700000000123,"attempts":0}"#,
        ),
        (
            Outbound::CameraHealth(CameraHealth {
                error_kind: Some(FailureKindDto::Timeout),
                attempts: Some(3),
                ..camera_health(true, CameraState::Degraded)
            }),
            r#"{"v":1,"type":"camera_health","snapshot":true,"camera":"cam-a","state":"degraded","since":1700000000123,"error_kind":"timeout","attempts":3}"#,
        ),
        (
            Outbound::CameraHealth(CameraHealth {
                since: None,
                attempts: None,
                ..camera_health(false, CameraState::Unsupervised)
            }),
            r#"{"v":1,"type":"camera_health","snapshot":false,"camera":"cam-a","state":"unsupervised"}"#,
        ),
        (
            Outbound::CameraHealth(CameraHealth {
                since: None,
                attempts: None,
                ..camera_health(false, CameraState::Removed)
            }),
            r#"{"v":1,"type":"camera_health","snapshot":false,"camera":"cam-a","state":"removed"}"#,
        ),
        (
            Outbound::StorageAlert(StorageAlert {
                snapshot: false,
                hot: tier(Some(true), Some(12), Some(25)),
                archive: ArchiveAlert {
                    tier: tier(None, None, Some(25)),
                    state: ArchiveStateDto::Unavailable,
                    unavailable_cause: Some(UnavailableCauseDto::NoMarker),
                },
                last_error: Some(TickErrorDto::HotVolume),
            }),
            r#"{"v":1,"type":"storage_alert","snapshot":false,"hot":{"below_floor":true,"free_percent":12,"min_free_percent":25},"archive":{"below_floor":null,"free_percent":null,"min_free_percent":25,"state":"unavailable","unavailable_cause":"no_marker"},"last_error":"hot_volume"}"#,
        ),
    ];
    for (message, want) in rows {
        assert_eq!(encode(&message).unwrap(), want);
    }
}

/// Every connection state the port can report has a wire state, and only the degraded one has an
/// error kind (the same rule as `GET /api/v1/cameras`).
#[test]
fn a_link_status_maps_to_one_wire_state_each() {
    let at = Timestamp::from_unix_millis(5);
    let link = |state| {
        Some(LinkStatus {
            state,
            since: at,
            last_failure: None,
            attempts: 2,
        })
    };
    let rows = [
        (link(LinkState::Streaming), CameraState::Streaming, None),
        (link(LinkState::Connecting), CameraState::Connecting, None),
        (link(LinkState::Backoff), CameraState::Backoff, None),
        (
            link(LinkState::Degraded(FailureKind::Auth)),
            CameraState::Degraded,
            Some(FailureKindDto::Auth),
        ),
        (None, CameraState::Unsupervised, None),
    ];
    for (status, state, kind) in rows {
        let view = CameraView::from_link(status);
        assert_eq!(view.state, state);
        assert_eq!(view.error_kind, kind);
        let supervised = status.is_some();
        assert_eq!(view.since, supervised.then_some(5));
        assert_eq!(view.attempts, supervised.then_some(2));
    }
}

#[test]
fn the_outbound_bound_is_exactly_4_kib() {
    #[derive(serde::Serialize)]
    struct Pad(String);
    #[derive(serde::Serialize)]
    struct Body {
        x: String,
    }
    // `{"v":1,` + `"x":"` ... : the envelope adds the version; pad to land on the boundary.
    let base = serde_json::to_string(&json!({"v": 1, "x": ""}))
        .unwrap()
        .len();
    let fits = Pad("a".repeat(MAX_OUTBOUND_BYTES - base));
    let ok = super::message::encode_body(&Body { x: fits.0.clone() }).unwrap();
    assert_eq!(ok.len(), MAX_OUTBOUND_BYTES);
    let over = super::message::encode_body(&Body {
        x: format!("{}a", fits.0),
    });
    assert_eq!(
        over,
        Err(EncodeError::TooLarge {
            len: MAX_OUTBOUND_BYTES + 1
        })
    );
}

#[test]
fn a_failing_serialiser_is_its_own_error() {
    struct Bad;
    impl serde::Serialize for Bad {
        fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("nope"))
        }
    }
    assert_eq!(
        super::message::encode_body(&Bad),
        Err(EncodeError::Serialize)
    );
}

/// The largest message the service can build is far under the bound: a 32-character camera id, the
/// longest state and kind, and every number at its maximum.
#[test]
fn the_largest_possible_message_fits_the_bound_with_room_to_spare() {
    let camera = Outbound::CameraHealth(CameraHealth {
        snapshot: false,
        camera: "x".repeat(32),
        state: CameraState::Unsupervised,
        since: Some(i64::MAX),
        error_kind: Some(FailureKindDto::Protocol),
        attempts: Some(u32::MAX),
    });
    let storage = Outbound::StorageAlert(StorageAlert {
        snapshot: false,
        hot: tier(Some(false), Some(100), Some(255)),
        archive: ArchiveAlert {
            tier: tier(Some(false), Some(100), Some(255)),
            state: ArchiveStateDto::Unavailable,
            unavailable_cause: Some(UnavailableCauseDto::SameFilesystem),
        },
        last_error: Some(TickErrorDto::HotVolume),
    });
    for m in [camera, storage] {
        let len = encode(&m).unwrap().len();
        assert!(len < MAX_OUTBOUND_BYTES / 4, "{len}");
    }
}

#[test]
fn the_epoch_is_16_lowercase_hex_characters() {
    assert_eq!(epoch_text([0; 8]), "0000000000000000");
    assert_eq!(epoch_text([0xff; 8]), "ffffffffffffffff");
    assert_eq!(
        epoch_text([0x01, 0xab, 0, 0, 0, 0, 0, 0x0f]),
        "01ab00000000000f"
    );
    let fresh = super::message::new_epoch().unwrap();
    assert_eq!(fresh.len(), 16);
    assert!(
        fresh
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );
    assert_ne!(
        fresh,
        super::message::new_epoch().unwrap(),
        "two boots share an epoch"
    );
}

// ---- inbound frames -------------------------------------------------------------------------

/// TEST-9: every kind of message the library can hand the task, at its smallest and at the
/// ceiling. The client sends nothing in v1: only control frames are acceptable.
#[test]
fn inbound_messages_are_classified_by_kind() {
    let max = "a".repeat(MAX_INBOUND_BYTES);
    let rows: Vec<(Message, Inbound)> = vec![
        (Message::Ping(Bytes::new()), Inbound::Ignore),
        (Message::Ping(Bytes::from(vec![0; 125])), Inbound::Ignore),
        (Message::Pong(Bytes::new()), Inbound::Pong),
        (Message::Pong(Bytes::from(vec![0; 125])), Inbound::Pong),
        (Message::Close(None), Inbound::PeerClosed),
        (
            Message::Close(Some(CloseFrame {
                code: 1000,
                reason: Utf8Bytes::from_static("bye"),
            })),
            Inbound::PeerClosed,
        ),
        (Message::Text(Utf8Bytes::from("")), Inbound::Close(1008)),
        (Message::Text(Utf8Bytes::from("{}")), Inbound::Close(1008)),
        (
            Message::Text(Utf8Bytes::from(r#"{"v":1,"type":"subscribe"}"#)),
            Inbound::Close(1008),
        ),
        (
            Message::Text(Utf8Bytes::from(max.as_str())),
            Inbound::Close(1008),
        ),
        (Message::Binary(Bytes::new()), Inbound::Close(1008)),
        (
            Message::Binary(Bytes::from(vec![0; 125])),
            Inbound::Close(1008),
        ),
    ];
    for (message, want) in rows {
        assert_eq!(classify(&message), want, "{message:?}");
    }
}

#[test]
fn a_capacity_error_is_1009_and_nothing_else_is() {
    let capacity = axum::Error::new(tungstenite::Error::Capacity(
        tungstenite::error::CapacityError::MessageTooLong {
            size: 126,
            max_size: 125,
        },
    ));
    assert_eq!(error_close(&capacity), Some(close_code::SIZE));
    let others: Vec<axum::Error> = vec![
        axum::Error::new(tungstenite::Error::ConnectionClosed),
        axum::Error::new(tungstenite::Error::Utf8(String::new())),
        axum::Error::new(tungstenite::Error::Io(std::io::Error::other("reset"))),
        axum::Error::new("not a tungstenite error"),
    ];
    for e in &others {
        assert_eq!(error_close(e), None, "{e}");
    }
}

// ---- liveness -------------------------------------------------------------------------------

const S: Duration = Duration::from_secs(1);

#[test]
fn the_ping_schedule_is_20_seconds_and_the_pong_window_10() {
    assert_eq!(PING_EVERY, 20 * S);
    assert_eq!(PONG_WITHIN, 10 * S);
    let mut l = Liveness::new(PING_EVERY, PONG_WITHIN);
    assert_eq!(l.deadline(), 20 * S);
    assert_eq!(l.on_time(Duration::ZERO), Action::Nothing);
    assert_eq!(l.on_time(Duration::from_millis(19_999)), Action::Nothing);
    assert_eq!(l.on_time(20 * S), Action::SendPing);
    // The pong is due 10 s after the ping, the next ping 20 s after it.
    assert_eq!(l.deadline(), 30 * S);
    assert_eq!(l.on_time(Duration::from_millis(29_999)), Action::Nothing);
    l.on_pong();
    assert_eq!(l.deadline(), 40 * S);
    assert_eq!(l.on_time(39 * S), Action::Nothing);
    assert_eq!(l.on_time(40 * S), Action::SendPing);
}

#[test]
fn no_pong_in_time_closes_and_a_late_check_still_closes() {
    let mut l = Liveness::new(PING_EVERY, PONG_WITHIN);
    assert_eq!(l.on_time(20 * S), Action::SendPing);
    assert_eq!(l.on_time(30 * S), Action::Close);
    // Checked late (a busy task): still a close, never a second ping.
    let mut l = Liveness::new(PING_EVERY, PONG_WITHIN);
    assert_eq!(l.on_time(25 * S), Action::SendPing);
    assert_eq!(l.on_time(36 * S), Action::Close);
    // While a ping is outstanding the next ping's time does not send another.
    let mut l = Liveness::new(S, 10 * S);
    assert_eq!(l.on_time(S), Action::SendPing);
    assert_eq!(l.on_time(3 * S), Action::Nothing);
}

#[test]
fn a_pong_with_no_ping_outstanding_changes_nothing() {
    let mut l = Liveness::new(PING_EVERY, PONG_WITHIN);
    l.on_pong();
    assert_eq!(l.deadline(), 20 * S);
    assert_eq!(l.on_time(20 * S), Action::SendPing);
}

// ---- caps -----------------------------------------------------------------------------------

fn token(id: &str) -> Principal {
    Principal::Token(id.to_owned())
}

fn user(id: i64) -> Principal {
    Principal::User(UserId::new(id).unwrap())
}

#[test]
fn the_caps_refuse_in_the_adr_order_and_release_on_drop() {
    let slots = Arc::new(Slots::default());
    // max 3 in all, 2 per principal.
    let a1 = slots.try_acquire(token("a"), 3, 2).unwrap();
    let a2 = slots.try_acquire(token("a"), 3, 2).unwrap();
    assert_eq!(
        slots.try_acquire(token("a"), 3, 2).unwrap_err(),
        Refusal::PerPrincipal
    );
    let b1 = slots.try_acquire(token("b"), 3, 2).unwrap();
    // Full: another principal gets the global refusal, but "a" (at its own cap) is told it is
    // over its share first: the per-principal check precedes the global one.
    assert_eq!(
        slots.try_acquire(token("c"), 3, 2).unwrap_err(),
        Refusal::Global
    );
    assert_eq!(
        slots.try_acquire(token("a"), 3, 2).unwrap_err(),
        Refusal::PerPrincipal
    );
    assert_eq!(slots.open(), 3);
    // Closing one frees exactly one slot.
    drop(a1);
    assert_eq!(slots.open(), 2);
    let c1 = slots.try_acquire(token("c"), 3, 2).unwrap();
    assert_eq!(
        slots.try_acquire(token("d"), 3, 2).unwrap_err(),
        Refusal::Global
    );
    drop((a2, b1, c1));
    assert_eq!(slots.open(), 0);
    assert_eq!(
        slots.principals(),
        0,
        "a principal's entry outlives its last socket"
    );
}

/// A token and a session user never share a count, even with the same text or number.
#[test]
fn principals_are_counted_apart() {
    let slots = Arc::new(Slots::default());
    let _t = slots.try_acquire(token("1"), 8, 1).unwrap();
    let _u = slots.try_acquire(user(1), 8, 1).unwrap();
    let _v = slots.try_acquire(user(2), 8, 1).unwrap();
    assert_eq!(
        slots.try_acquire(user(1), 8, 1).unwrap_err(),
        Refusal::PerPrincipal
    );
    assert_eq!(
        slots.try_acquire(token("1"), 8, 1).unwrap_err(),
        Refusal::PerPrincipal
    );
    assert_eq!(slots.principals(), 3);
}

/// Boundary table: at the limit and one over, for both caps.
#[test]
fn the_caps_hold_at_the_limit_and_one_over() {
    for (max_total, max_per) in [(1, 1), (2, 1), (4, 4), (16, 4), (64, 16)] {
        let slots = Arc::new(Slots::default());
        let mut held = Vec::new();
        // Fill with distinct principals up to the global cap.
        for i in 0..max_total {
            held.push(
                slots
                    .try_acquire(token(&format!("p{i}")), max_total, max_per)
                    .unwrap(),
            );
        }
        assert_eq!(
            slots
                .try_acquire(token("extra"), max_total, max_per)
                .unwrap_err(),
            Refusal::Global,
            "{max_total}"
        );
        drop(held);
        // One principal up to its cap.
        let mut mine = Vec::new();
        for _ in 0..max_per.min(max_total) {
            mine.push(slots.try_acquire(token("me"), max_total, max_per).unwrap());
        }
        assert_eq!(
            slots
                .try_acquire(token("me"), max_total, max_per)
                .unwrap_err(),
            Refusal::PerPrincipal,
            "{max_per}"
        );
    }
}

#[test]
fn a_cap_of_zero_refuses_everything() {
    let slots = Arc::new(Slots::default());
    assert_eq!(
        slots.try_acquire(token("a"), 0, 0).unwrap_err(),
        Refusal::PerPrincipal
    );
    assert_eq!(
        slots.try_acquire(token("a"), 0, 1).unwrap_err(),
        Refusal::Global
    );
}

// ---- the hub's diff -------------------------------------------------------------------------

fn view(state: CameraState, since: i64, attempts: u32) -> CameraView {
    CameraView {
        state,
        since: Some(since),
        error_kind: None,
        attempts: Some(attempts),
    }
}

fn degraded(kind: FailureKindDto, since: i64, attempts: u32) -> CameraView {
    CameraView {
        state: CameraState::Degraded,
        error_kind: Some(kind),
        ..view(CameraState::Degraded, since, attempts)
    }
}

fn ids(out: &[Outbound]) -> Vec<(String, CameraState, bool)> {
    out.iter()
        .map(|m| match m {
            Outbound::CameraHealth(c) => (c.camera.clone(), c.state, c.snapshot),
            other => panic!("not a camera message: {other:?}"),
        })
        .collect()
}

#[test]
fn a_camera_is_announced_once_and_then_only_when_its_state_changes() {
    let mut s = HubState::default();
    let first = s.apply_cameras(Some(vec![(
        "a".into(),
        view(CameraState::Connecting, 1, 0),
    )]));
    assert_eq!(
        ids(&first),
        [("a".to_owned(), CameraState::Connecting, false)]
    );
    // The same state again, with a later `since` and more attempts: nothing to say.
    let same = s.apply_cameras(Some(vec![(
        "a".into(),
        view(CameraState::Connecting, 9, 4),
    )]));
    assert_eq!(same.len(), 0);
    let next = s.apply_cameras(Some(vec![(
        "a".into(),
        view(CameraState::Streaming, 10, 0),
    )]));
    assert_eq!(
        ids(&next),
        [("a".to_owned(), CameraState::Streaming, false)]
    );
}

#[test]
fn a_changed_failure_kind_while_degraded_is_a_push_but_a_changed_count_is_not() {
    let mut s = HubState::default();
    s.apply_cameras(Some(vec![(
        "a".into(),
        degraded(FailureKindDto::Timeout, 1, 3),
    )]));
    assert_eq!(
        s.apply_cameras(Some(vec![(
            "a".into(),
            degraded(FailureKindDto::Timeout, 1, 4)
        )]))
        .len(),
        0
    );
    let out = s.apply_cameras(Some(vec![(
        "a".into(),
        degraded(FailureKindDto::Auth, 1, 4),
    )]));
    assert_eq!(out.len(), 1);
    let Outbound::CameraHealth(c) = &out[0] else {
        panic!("{out:?}")
    };
    assert_eq!(c.error_kind, Some(FailureKindDto::Auth));
}

#[test]
fn an_unreadable_directory_concludes_nothing_and_a_missing_camera_is_removed_once() {
    let mut s = HubState::default();
    s.apply_cameras(Some(vec![
        ("a".into(), view(CameraState::Streaming, 1, 0)),
        ("b".into(), view(CameraState::Streaming, 1, 0)),
    ]));
    assert!(
        s.apply_cameras(None).is_empty(),
        "an error is not an empty directory"
    );
    assert_eq!(s.snapshot().len(), 2);
    let out = s.apply_cameras(Some(vec![("a".into(), view(CameraState::Streaming, 1, 0))]));
    assert_eq!(ids(&out), [("b".to_owned(), CameraState::Removed, false)]);
    assert_eq!(
        s.apply_cameras(Some(vec![("a".into(), view(CameraState::Streaming, 1, 0))]))
            .len(),
        0
    );
    // A camera that comes back is announced again.
    let back = s.apply_cameras(Some(vec![
        ("a".into(), view(CameraState::Streaming, 1, 0)),
        ("b".into(), view(CameraState::Connecting, 5, 0)),
    ]));
    assert_eq!(
        ids(&back),
        [("b".to_owned(), CameraState::Connecting, false)]
    );
}

#[test]
fn simultaneous_changes_come_out_in_a_fixed_order() {
    let mut s = HubState::default();
    s.apply_cameras(Some(vec![
        ("c".into(), view(CameraState::Streaming, 1, 0)),
        ("a".into(), view(CameraState::Streaming, 1, 0)),
        ("z".into(), view(CameraState::Streaming, 1, 0)),
    ]));
    let out = s.apply_cameras(Some(vec![
        ("c".into(), view(CameraState::Backoff, 2, 1)),
        ("a".into(), view(CameraState::Backoff, 2, 1)),
    ]));
    // Changed cameras by id, then the removed one.
    assert_eq!(
        ids(&out),
        [
            ("a".to_owned(), CameraState::Backoff, false),
            ("c".to_owned(), CameraState::Backoff, false),
            ("z".to_owned(), CameraState::Removed, false),
        ]
    );
}

#[test]
fn storage_is_pushed_when_a_threshold_or_the_archive_state_changes_not_for_free_space() {
    let mut s = HubState::default();
    assert!(s.apply_storage(None).is_none());
    let first = s.apply_storage(Some(storage_view(false))).unwrap();
    assert!(matches!(
        first,
        Outbound::StorageAlert(StorageAlert {
            snapshot: false,
            ..
        })
    ));
    // Only the free-space number moves: not a push.
    let mut moved = storage_view(false);
    moved.hot.free_percent = Some(39);
    moved.archive.tier.free_percent = Some(70);
    assert!(s.apply_storage(Some(moved)).is_none());
    // An unreadable port concludes nothing.
    assert!(s.apply_storage(None).is_none());
    let rows: Vec<(&str, StorageView)> = vec![
        ("hot crosses its floor", storage_view(true)),
        (
            "archive crosses its floor",
            StorageView {
                archive: ArchiveAlert {
                    tier: tier(Some(true), Some(10), Some(25)),
                    ..storage_view(true).archive
                },
                ..storage_view(true)
            },
        ),
        (
            "archive state",
            StorageView {
                archive: ArchiveAlert {
                    state: ArchiveStateDto::Full,
                    ..storage_view(true).archive
                },
                ..storage_view(true)
            },
        ),
        (
            "archive cause",
            StorageView {
                archive: ArchiveAlert {
                    state: ArchiveStateDto::Unavailable,
                    unavailable_cause: Some(UnavailableCauseDto::ReadOnly),
                    ..storage_view(true).archive
                },
                ..storage_view(true)
            },
        ),
        (
            "archive cause changes",
            StorageView {
                archive: ArchiveAlert {
                    state: ArchiveStateDto::Unavailable,
                    unavailable_cause: Some(UnavailableCauseDto::Missing),
                    ..storage_view(true).archive
                },
                ..storage_view(true)
            },
        ),
        (
            "tick error",
            StorageView {
                last_error: Some(TickErrorDto::Index),
                ..storage_view(true)
            },
        ),
        ("everything back", storage_view(false)),
    ];
    for (name, v) in rows {
        let out = s
            .apply_storage(Some(v))
            .unwrap_or_else(|| panic!("{name}: no push"));
        assert!(
            matches!(
                out,
                Outbound::StorageAlert(StorageAlert {
                    snapshot: false,
                    ..
                })
            ),
            "{name}"
        );
        // The same view again is not a push.
        assert!(s.apply_storage(Some(v)).is_none(), "{name}: repeated");
    }
}

#[test]
fn a_snapshot_carries_every_camera_and_the_storage_state() {
    let mut s = HubState::default();
    assert_eq!(s.snapshot().len(), 0);
    s.apply_cameras(Some(vec![
        ("b".into(), view(CameraState::Streaming, 1, 0)),
        ("a".into(), degraded(FailureKindDto::Refused, 2, 5)),
    ]));
    s.apply_storage(Some(storage_view(true)));
    // A same-state refresh updates what the snapshot says (`attempts`) without a push.
    s.apply_cameras(Some(vec![
        ("b".into(), view(CameraState::Streaming, 1, 0)),
        ("a".into(), degraded(FailureKindDto::Refused, 2, 6)),
    ]));
    let snap = s.snapshot();
    assert_eq!(snap.len(), 3);
    let Outbound::CameraHealth(a) = &snap[0] else {
        panic!()
    };
    assert_eq!(
        (a.camera.as_str(), a.snapshot, a.attempts),
        ("a", true, Some(6))
    );
    assert!(matches!(&snap[1], Outbound::CameraHealth(b) if b.camera == "b" && b.snapshot));
    assert!(matches!(
        &snap[2],
        Outbound::StorageAlert(StorageAlert { snapshot: true, .. })
    ));
}

// ---- the ports ------------------------------------------------------------------------------

fn cam(id: &str) -> Camera {
    Camera::new(
        CameraId::new(id).unwrap(),
        DisplayName::new("Synthetic Cam").unwrap(),
        ModelRef::new("acme", "model-1").unwrap(),
        Host::new("192.0.2.10").unwrap(),
        NonZeroU16::new(554).unwrap(),
        StreamSet::new(RtspPath::new("/main").unwrap(), None),
    )
}

#[derive(Clone, Default)]
struct Dir {
    cameras: Arc<Mutex<Vec<String>>>,
    fail: Arc<Mutex<bool>>,
    /// While true `list` never answers.
    hang: Arc<Mutex<bool>>,
}

impl CameraDirectory for Dir {
    fn list(&self) -> impl Future<Output = Result<Vec<Camera>, DirectoryError>> + Send {
        let out = if *self.fail.lock().unwrap() {
            Err(DirectoryError)
        } else {
            Ok(self
                .cameras
                .lock()
                .unwrap()
                .iter()
                .map(|id| cam(id))
                .collect())
        };
        let hang = *self.hang.lock().unwrap();
        async move {
            if hang {
                std::future::pending::<()>().await;
            }
            out
        }
    }
    fn get(
        &self,
        _id: &CameraId,
    ) -> impl Future<Output = Result<Option<Camera>, DirectoryError>> + Send {
        std::future::ready(Ok(None))
    }
}

#[derive(Clone, Default)]
struct Links(Arc<Mutex<HashMap<String, LinkStatus>>>);

impl Links {
    fn set(&self, id: &str, state: LinkState, since: i64) {
        self.0.lock().unwrap().insert(
            id.to_owned(),
            LinkStatus {
                state,
                since: Timestamp::from_unix_millis(since),
                last_failure: None,
                attempts: 0,
            },
        );
    }
}

impl CameraStatus for Links {
    fn status(&self, id: &CameraId) -> impl Future<Output = Option<LinkStatus>> + Send {
        std::future::ready(self.0.lock().unwrap().get(id.as_str()).copied())
    }
}

#[derive(Clone)]
struct Stor(Arc<Mutex<Option<StorageSnapshot>>>, Arc<Mutex<bool>>);

impl Stor {
    fn set(&self, s: StorageSnapshot) {
        *self.0.lock().unwrap() = Some(s);
    }

    /// While true `snapshot` never answers.
    fn hang(&self, on: bool) {
        *self.1.lock().unwrap() = on;
    }
}

impl StorageStatus for Stor {
    fn snapshot(&self) -> impl Future<Output = Result<StorageSnapshot, StorageStatusError>> + Send {
        let out = self.0.lock().unwrap().ok_or(StorageStatusError);
        let hang = *self.1.lock().unwrap();
        async move {
            if hang {
                std::future::pending::<()>().await;
            }
            out
        }
    }
}

fn snapshot(hot_free: u64, archive: ArchiveCondition) -> StorageSnapshot {
    let min = MinFreePercent::new(25).unwrap();
    let vol = |free| {
        Some(VolumeStatus::new(
            VolumeSpace {
                capacity_bytes: 1000,
                free_bytes: free,
            },
            min,
        ))
    };
    let mut s = StorageSnapshot::initial();
    s.hot = TierStatus::new(min, vol(hot_free), 3, None, None);
    s.archive = TierStatus::new(min, vol(800), 0, None, None);
    s.archive_condition = archive;
    s.last_tick = Some(Timestamp::from_unix_millis(1));
    s
}

struct Rig {
    hub: Arc<Hub<Dir, Links, Stor>>,
    dir: Dir,
    links: Links,
    stor: Stor,
}

fn rig_with_epoch(epoch: Option<String>) -> Rig {
    let dir = Dir::default();
    let links = Links::default();
    let stor = Stor(
        Arc::new(Mutex::new(Some(snapshot(600, ArchiveCondition::Available)))),
        Arc::default(),
    );
    let ports = Arc::new(CameraPorts {
        directory: dir.clone(),
        status: links.clone(),
    });
    let hub = Hub::with_epoch(ports, Arc::new(stor.clone()), epoch);
    Rig {
        hub,
        dir,
        links,
        stor,
    }
}

fn rig() -> Rig {
    rig_with_epoch(Some("0123456789abcdef".to_owned()))
}

impl Rig {
    fn add_camera(&self, id: &str, state: LinkState) {
        self.dir.cameras.lock().unwrap().push(id.to_owned());
        self.links.set(id, state, 1_700_000_000_000);
    }
}

struct FixedClock(i64);

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_unix_millis(self.0)
    }
}

/// A re-validation that always finds the credential good: for the tests of everything else.
struct AlwaysValid;

impl Revalidate for AlwaysValid {
    fn check(
        self: Arc<Self>,
        _credential: Credential,
    ) -> crate::auth::BoxFuture<'static, Result<Verdict, CheckError>> {
        Box::pin(std::future::ready(Ok(Verdict::Valid)))
    }
}

fn always_valid() -> Revalidation {
    Revalidation {
        since: tokio::time::Instant::now(),
        credential: Credential::Token("t".to_owned()),
        checker: Arc::new(AlwaysValid),
    }
}

fn settings(shutdown: ShutdownSignal) -> EventSocketSettings {
    EventSocketSettings::new(16, 4, shutdown, Arc::new(FixedClock(1_764_410_000_123)))
}

// ---- hub over the ports ---------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_poll_turns_port_state_into_snapshot_and_feed_messages() {
    let r = rig();
    r.add_camera("cam-a", LinkState::Streaming);
    r.hub.poll_once().await;
    let snap = r.hub.snapshot_now();
    assert_eq!(snap.len(), 2, "{snap:?}");
    let joined = r.hub.join(8);
    let mut feed = joined.feed;
    assert_eq!(joined.snapshot.len(), 2);
    // A change after the join arrives on the feed, not in the snapshot taken with it.
    r.links.set("cam-a", LinkState::Backoff, 2);
    r.hub.poll_once().await;
    let frame = feed.try_recv().unwrap();
    let v: Value = serde_json::from_str(&frame).unwrap();
    assert_eq!(
        (
            v["type"].as_str(),
            v["state"].as_str(),
            v["snapshot"].as_bool()
        ),
        (Some("camera_health"), Some("backoff"), Some(false))
    );
    assert!(feed.try_recv().is_err(), "one change, one message");
}

#[tokio::test(start_paused = true)]
async fn an_unreadable_port_keeps_the_last_state_and_says_nothing() {
    let r = rig();
    r.add_camera("cam-a", LinkState::Streaming);
    r.hub.poll_once().await;
    let mut feed = r.hub.join(8).feed;
    *r.dir.fail.lock().unwrap() = true;
    *r.stor.0.lock().unwrap() = None;
    r.hub.poll_once().await;
    assert!(feed.try_recv().is_err());
    assert_eq!(r.hub.snapshot_now().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn the_poller_starts_once_follows_the_ports_and_ends_with_the_hub() {
    let r = rig();
    r.add_camera("cam-a", LinkState::Streaming);
    let mut feed = r.hub.join(8).feed;
    let handle = r
        .hub
        .ensure_poller(ShutdownSignal::never())
        .expect("the first call starts it");
    assert!(
        r.hub.ensure_poller(ShutdownSignal::never()).is_none(),
        "a second poller"
    );
    r.hub.poll_once().await;
    let _ = feed.try_recv().unwrap();
    r.links
        .set("cam-a", LinkState::Degraded(FailureKind::Timeout), 3);
    tokio::time::sleep(POLL_EVERY * 2).await;
    assert!(
        feed.try_recv().is_ok(),
        "the poller did not report the change"
    );
    // The hub going away ends it, whatever the subscribers do.
    let keep_alive = feed;
    drop(r);
    tokio::time::timeout(POLL_EVERY * 3, handle)
        .await
        .expect("the poller outlived the hub")
        .unwrap();
    drop(keep_alive);
}

/// No subscriber, no poll: the poller ends, and the next socket to join starts it again.
#[tokio::test(start_paused = true)]
async fn the_poller_stops_when_nobody_is_subscribed_and_restarts_on_the_next_join() {
    let r = rig();
    r.add_camera("cam-a", LinkState::Streaming);
    let feed = r.hub.join(8).feed;
    let first = r.hub.ensure_poller(ShutdownSignal::never()).unwrap();
    assert_eq!(r.hub.subscribers(), 1);
    drop(feed);
    assert_eq!(r.hub.subscribers(), 0);
    tokio::time::timeout(POLL_EVERY * 3, first)
        .await
        .expect("the poller ran on with no subscriber")
        .unwrap();
    // A new socket joins: a new poller runs and reports changes.
    let mut feed = r.hub.join(8).feed;
    let second = r
        .hub
        .ensure_poller(ShutdownSignal::never())
        .expect("the poller was not restarted");
    r.hub.poll_once().await;
    let _ = feed.try_recv();
    r.links.set("cam-a", LinkState::Backoff, 5);
    tokio::time::sleep(POLL_EVERY * 2).await;
    assert!(feed.try_recv().is_ok());
    assert!(!second.is_finished());
}

#[tokio::test(start_paused = true)]
async fn the_poller_stops_on_the_shutdown_signal_and_a_later_join_restarts_it() {
    let r = rig();
    let _feed = r.hub.join(8).feed;
    let (trigger, signal) = shutdown_channel();
    let handle = r.hub.ensure_poller(signal).unwrap();
    trigger.fire();
    tokio::time::timeout(POLL_EVERY * 3, handle)
        .await
        .expect("the poller ignored the shutdown signal")
        .unwrap();
    assert!(
        r.hub.ensure_poller(ShutdownSignal::never()).is_some(),
        "the flag stayed set after the stop"
    );
}

/// A camera port that hangs costs the camera state only: the storage state still gets through,
/// and the poll takes no longer than one port's bound.
#[tokio::test(start_paused = true)]
async fn a_hung_camera_port_does_not_silence_the_storage_state() {
    let r = rig();
    r.add_camera("cam-a", LinkState::Streaming);
    r.hub.poll_once().await;
    let mut feed = r.hub.join(8).feed;
    *r.dir.hang.lock().unwrap() = true;
    r.stor.set(snapshot(100, ArchiveCondition::Available));
    let began = tokio::time::Instant::now();
    r.hub.poll_once().await;
    assert_eq!(began.elapsed(), super::hub::POLL_TIMEOUT);
    let v: Value = serde_json::from_str(&feed.try_recv().unwrap()).unwrap();
    assert_eq!(v["type"], "storage_alert");
    assert_eq!(v["hot"]["below_floor"], true);
    // And the other way round: a hung storage port does not hold back a camera change.
    *r.dir.hang.lock().unwrap() = false;
    r.stor.hang(true);
    r.links.set("cam-a", LinkState::Backoff, 9);
    let began = tokio::time::Instant::now();
    r.hub.poll_once().await;
    assert_eq!(began.elapsed(), super::hub::POLL_TIMEOUT);
    let v: Value = serde_json::from_str(&feed.try_recv().unwrap()).unwrap();
    assert_eq!(v["state"], "backoff");
}

#[test]
fn port_failure_logs_are_sampled_one_in_64() {
    let counter = std::sync::atomic::AtomicU64::new(0);
    let hits: Vec<bool> = (0..130).map(|_| super::hub::sampled(&counter)).collect();
    let at: Vec<usize> = hits
        .iter()
        .enumerate()
        .filter(|(_, h)| **h)
        .map(|(i, _)| i)
        .collect();
    assert_eq!(at, [0, 64, 128]);
}

#[tokio::test(start_paused = true)]
async fn the_feed_takes_its_capacity_from_the_first_subscriber() {
    let r = rig();
    for i in 0..3 {
        r.add_camera(&format!("c{i}"), LinkState::Streaming);
    }
    r.hub.poll_once().await;
    let mut a = r.hub.join(2).feed;
    // A later, larger request does not resize it.
    let mut b = r.hub.join(1000).feed;
    for i in 0..3 {
        r.links.set(&format!("c{i}"), LinkState::Backoff, 5);
    }
    r.hub.poll_once().await;
    for feed in [&mut a, &mut b] {
        assert!(matches!(
            feed.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(1))
        ));
    }
    assert_eq!(DEFAULT_FEED_CAPACITY, 4096);
}

// ---- the session over a fake wire -----------------------------------------------------------

struct FakeWire {
    inbound: mpsc::UnboundedReceiver<Result<Message, axum::Error>>,
    outbound: mpsc::UnboundedSender<Message>,
    /// While false a send never completes (a peer that does not read).
    open: watch::Receiver<bool>,
    /// When set, each send also takes a permit: a peer that reads exactly so many messages.
    meter: Option<Arc<tokio::sync::Semaphore>>,
}

impl Wire for FakeWire {
    fn recv(&mut self) -> impl Future<Output = Option<Result<Message, axum::Error>>> + Send {
        self.inbound.recv()
    }

    async fn send(&mut self, message: Message) -> Result<(), axum::Error> {
        let _ = self.open.wait_for(|open| *open).await;
        if let Some(Ok(permit)) = match &self.meter {
            Some(meter) => Some(meter.acquire().await),
            None => None,
        } {
            permit.forget();
        }
        self.outbound
            .send(message)
            .map_err(|_| axum::Error::new("the peer is gone"))
    }
}

struct Peer {
    to_server: mpsc::UnboundedSender<Result<Message, axum::Error>>,
    from_server: mpsc::UnboundedReceiver<Message>,
    reading: watch::Sender<bool>,
}

fn wire() -> (FakeWire, Peer) {
    let (to_server, inbound) = mpsc::unbounded_channel();
    let (outbound, from_server) = mpsc::unbounded_channel();
    let (reading, open) = watch::channel(true);
    (
        FakeWire {
            inbound,
            outbound,
            open,
            meter: None,
        },
        Peer {
            to_server,
            from_server,
            reading,
        },
    )
}

impl Peer {
    /// The next message, or `None` when the server dropped the socket.
    async fn next(&mut self) -> Option<Message> {
        tokio::time::timeout(Duration::from_secs(3600), self.from_server.recv())
            .await
            .expect("the server sent nothing for an hour")
    }

    async fn json(&mut self) -> Value {
        match self.next().await {
            Some(Message::Text(t)) => serde_json::from_str(t.as_str()).unwrap(),
            other => panic!("expected a text message, got {other:?}"),
        }
    }

    async fn expect_close(&mut self, code: u16) {
        match self.next().await {
            Some(Message::Close(Some(f))) => assert_eq!(f.code, code, "{f:?}"),
            other => panic!("expected a close {code}, got {other:?}"),
        }
    }

    fn send(&self, m: Message) {
        let _ = self.to_server.send(Ok(m));
    }

    /// Whether anything is waiting (without waiting).
    fn pending(&mut self) -> Option<Message> {
        self.from_server.try_recv().ok()
    }
}

struct Running {
    peer: Peer,
    task: JoinHandle<()>,
    rig: Rig,
    slots: Arc<Slots>,
}

fn start(rig: Rig, shutdown: ShutdownSignal, capacity: Option<usize>) -> Running {
    let (w, peer) = wire();
    let slots = Arc::clone(&rig.hub.slots);
    let slot = slots.try_acquire(token("t"), 16, 4).unwrap();
    let mut s = settings(shutdown);
    if let Some(c) = capacity {
        s = s.with_feed_capacity(c);
    }
    let task = tokio::spawn(run(
        w,
        Arc::clone(&rig.hub),
        slot,
        "0123456789abcdef".to_owned(),
        s,
        always_valid(),
    ));
    Running {
        peer,
        task,
        rig,
        slots,
    }
}

fn simple_start() -> Running {
    start(rig(), ShutdownSignal::never(), None)
}

impl Running {
    /// The hello and the connect snapshot of a rig with one camera and the storage state.
    async fn connected(&mut self) {
        let hello = self.peer.json().await;
        assert_eq!(hello["type"], "hello");
        let cam = self.peer.json().await;
        assert_eq!(cam["type"], "camera_health");
        let storage = self.peer.json().await;
        assert_eq!(storage["type"], "storage_alert");
    }

    async fn ended(self) -> (Peer, Arc<Slots>) {
        tokio::time::timeout(Duration::from_secs(3600), self.task)
            .await
            .expect("the session task never ended")
            .unwrap();
        (self.peer, self.slots)
    }
}

fn camera_rig() -> Rig {
    let r = rig();
    r.add_camera("cam-a", LinkState::Streaming);
    r
}

#[tokio::test(start_paused = true)]
async fn the_connect_sequence_is_hello_then_the_current_state() {
    let mut run = start(camera_rig(), ShutdownSignal::never(), None);
    let hello = run.peer.json().await;
    assert_eq!(
        hello,
        json!({"v":1,"type":"hello","epoch":"0123456789abcdef","server_time":1_764_410_000_123_i64})
    );
    let cam = run.peer.json().await;
    assert_eq!(cam["type"], "camera_health");
    assert_eq!(cam["camera"], "cam-a");
    assert_eq!(cam["state"], "streaming");
    assert_eq!(cam["snapshot"], true);
    let storage = run.peer.json().await;
    assert_eq!(storage["type"], "storage_alert");
    assert_eq!(storage["snapshot"], true);
    assert_eq!(storage["hot"]["below_floor"], false);
    assert_eq!(run.slots.open(), 1, "the task holds the cap slot");
}

#[tokio::test(start_paused = true)]
async fn a_camera_state_change_reaches_a_connected_socket() {
    let mut run = start(camera_rig(), ShutdownSignal::never(), None);
    run.connected().await;
    run.rig
        .links
        .set("cam-a", LinkState::Degraded(FailureKind::Refused), 9);
    let push = run.peer.json().await;
    assert_eq!(push["type"], "camera_health");
    assert_eq!(push["snapshot"], false);
    assert_eq!(push["state"], "degraded");
    assert_eq!(push["error_kind"], "refused");
    assert_eq!(push["since"], 9);
}

#[tokio::test(start_paused = true)]
async fn a_storage_threshold_change_reaches_a_connected_socket() {
    let mut run = start(camera_rig(), ShutdownSignal::never(), None);
    run.connected().await;
    // Free space moves but stays above the floor: nothing is pushed.
    run.rig.stor.set(snapshot(500, ArchiveCondition::Available));
    // Then it crosses the floor (25% of 1000).
    tokio::time::sleep(POLL_EVERY * 3).await;
    assert!(run.peer.pending().is_none(), "a free-space move was pushed");
    run.rig.stor.set(snapshot(100, ArchiveCondition::Available));
    let push = run.peer.json().await;
    assert_eq!(push["type"], "storage_alert");
    assert_eq!(push["snapshot"], false);
    assert_eq!(push["hot"]["below_floor"], true);
    assert_eq!(push["hot"]["free_percent"], 10);
    run.rig.stor.set(snapshot(
        100,
        ArchiveCondition::Unavailable(ArchiveUnavailableCause::ReadOnly),
    ));
    let push = run.peer.json().await;
    assert_eq!(push["archive"]["state"], "unavailable");
    assert_eq!(push["archive"]["unavailable_cause"], "read_only");
    let mut s = snapshot(
        100,
        ArchiveCondition::Unavailable(ArchiveUnavailableCause::ReadOnly),
    );
    s.last_error = Some(TickErrorKind::Index);
    run.rig.stor.set(s);
    let push = run.peer.json().await;
    assert_eq!(push["last_error"], "index");
}

#[tokio::test(start_paused = true)]
async fn an_unchanged_state_pushes_nothing() {
    let mut run = start(camera_rig(), ShutdownSignal::never(), None);
    run.connected().await;
    tokio::time::sleep(POLL_EVERY * 15).await;
    assert!(run.peer.pending().is_none());
}

/// TEST-9 over the kinds of inbound message: a data frame closes `1008` and ends the task; a
/// capacity error closes `1009`; control frames keep the socket open.
#[tokio::test(start_paused = true)]
async fn a_data_frame_closes_with_1008_and_a_capacity_error_with_1009() {
    let text = |s: &str| Message::Text(Utf8Bytes::from(s));
    let rows: Vec<(&str, Message, u16)> = vec![
        ("empty text", text(""), 1008),
        ("text", text("hello"), 1008),
        ("subscribe", text(r#"{"v":1,"type":"subscribe"}"#), 1008),
        ("max text", text(&"a".repeat(125)), 1008),
        ("empty binary", Message::Binary(Bytes::new()), 1008),
        ("binary", Message::Binary(Bytes::from(vec![1, 2, 3])), 1008),
    ];
    for (name, message, code) in rows {
        let mut run = start(camera_rig(), ShutdownSignal::never(), None);
        run.connected().await;
        run.peer.send(message);
        run.peer.expect_close(code).await;
        // The peer answers the close; the task ends and frees its slot.
        run.peer.send(Message::Close(None));
        let (_, slots) = run.ended().await;
        assert_eq!(slots.open(), 0, "{name}: the slot outlived the socket");
    }
    let mut run = simple_start();
    run.connected_without_camera().await;
    let too_big = axum::Error::new(tungstenite::Error::Capacity(
        tungstenite::error::CapacityError::MessageTooLong {
            size: 126,
            max_size: 125,
        },
    ));
    let _ = run.peer.to_server.send(Err(too_big));
    run.peer.expect_close(1009).await;
    run.peer.send(Message::Close(None));
    run.ended().await;
}

impl Running {
    async fn connected_without_camera(&mut self) {
        assert_eq!(self.peer.json().await["type"], "hello");
        assert_eq!(self.peer.json().await["type"], "storage_alert");
    }
}

#[tokio::test(start_paused = true)]
async fn control_frames_keep_the_socket_open_and_other_errors_just_end_it() {
    let mut run = start(camera_rig(), ShutdownSignal::never(), None);
    run.connected().await;
    run.peer.send(Message::Ping(Bytes::from_static(b"x")));
    run.peer.send(Message::Pong(Bytes::new()));
    run.rig.links.set("cam-a", LinkState::Backoff, 2);
    assert_eq!(run.peer.json().await["state"], "backoff");
    assert!(!run.task.is_finished());
    // A malformed frame: the library's own error, not a size error. No close frame is sent.
    let _ = run
        .peer
        .to_server
        .send(Err(axum::Error::new(tungstenite::Error::Utf8(
            String::new(),
        ))));
    let (mut peer, slots) = run.ended().await;
    assert!(
        peer.pending().is_none(),
        "a close frame answered a malformed frame"
    );
    assert_eq!(slots.open(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_close_from_the_peer_ends_the_socket_and_so_does_a_vanished_peer() {
    let mut run = start(camera_rig(), ShutdownSignal::never(), None);
    run.connected().await;
    let closing = tokio::time::Instant::now();
    run.peer.send(Message::Close(Some(CloseFrame {
        code: 1000,
        reason: Utf8Bytes::from_static("bye"),
    })));
    run.ended().await;
    // The library's reply to the peer's close is flushed by one more read, bounded; the socket
    // does not go on to wait for a ping that nobody will answer.
    assert!(closing.elapsed() <= CLOSE_WAIT, "{:?}", closing.elapsed());
    let mut run = start(camera_rig(), ShutdownSignal::never(), None);
    run.connected().await;
    drop(run.peer.to_server.clone());
    let Running { peer, task, .. } = run;
    drop(peer.to_server);
    tokio::time::timeout(Duration::from_secs(3600), task)
        .await
        .expect("a vanished peer did not end the socket")
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn the_server_pings_every_20_seconds_and_closes_1001_when_no_pong_comes() {
    let mut run = start(camera_rig(), ShutdownSignal::never(), None);
    run.connected().await;
    let t0 = tokio::time::Instant::now();
    assert!(matches!(run.peer.next().await, Some(Message::Ping(_))));
    assert_eq!(t0.elapsed(), PING_EVERY);
    // The pong arrives in time: the next ping is 20 s after the first.
    run.peer.send(Message::Pong(Bytes::new()));
    assert!(matches!(run.peer.next().await, Some(Message::Ping(_))));
    assert_eq!(t0.elapsed(), PING_EVERY * 2);
    // No pong this time: the close is 10 s after the ping.
    let pinged = tokio::time::Instant::now();
    run.peer.expect_close(1001).await;
    assert_eq!(pinged.elapsed(), PONG_WITHIN);
    run.peer.send(Message::Close(None));
    run.ended().await;
}

#[tokio::test(start_paused = true)]
async fn a_pong_after_the_window_is_too_late() {
    let mut run = start(camera_rig(), ShutdownSignal::never(), None);
    run.connected().await;
    assert!(matches!(run.peer.next().await, Some(Message::Ping(_))));
    // Past the window by a millisecond: the socket is closed `1001` and the late pong is moot.
    tokio::time::sleep(PONG_WITHIN + Duration::from_millis(1)).await;
    run.peer.send(Message::Pong(Bytes::new()));
    run.peer.expect_close(1001).await;
}

/// A peer that never reads: the send that does not complete in 5 s drops the socket with no close
/// frame, and the slot comes back.
#[tokio::test(start_paused = true)]
async fn a_send_that_stalls_for_5_seconds_drops_the_socket_without_a_close_frame() {
    let mut run = start(camera_rig(), ShutdownSignal::never(), None);
    run.connected().await;
    run.peer.reading.send_replace(false);
    let stalled = tokio::time::Instant::now();
    run.rig.links.set("cam-a", LinkState::Backoff, 2);
    let task = run.task;
    tokio::time::timeout(Duration::from_secs(3600), task)
        .await
        .expect("a stalled send never ended the socket")
        .unwrap();
    // The change was polled within a second, then the send stalled for exactly the timeout.
    let waited = stalled.elapsed();
    assert!(
        waited >= SEND_TIMEOUT && waited <= SEND_TIMEOUT + POLL_EVERY + POLL_EVERY,
        "{waited:?}"
    );
    run.peer.reading.send_replace(true);
    assert!(
        run.peer.pending().is_none(),
        "a close frame was queued behind stuck data"
    );
    assert_eq!(run.slots.open(), 0);
}

/// The hello itself can stall (a peer that never reads from the first byte).
#[tokio::test(start_paused = true)]
async fn a_peer_that_never_reads_from_the_start_is_dropped_after_5_seconds() {
    let (w, peer) = wire();
    peer.reading.send_replace(false);
    let r = camera_rig();
    let slots = Arc::clone(&r.hub.slots);
    let slot = slots.try_acquire(token("t"), 16, 4).unwrap();
    let started = tokio::time::Instant::now();
    run(
        w,
        Arc::clone(&r.hub),
        slot,
        "e".to_owned(),
        settings(ShutdownSignal::never()),
        always_valid(),
    )
    .await;
    assert_eq!(started.elapsed(), SEND_TIMEOUT);
    assert_eq!(slots.open(), 0);
}

#[tokio::test(start_paused = true)]
async fn shutdown_closes_1001_and_frees_the_slot() {
    let (trigger, signal) = shutdown_channel();
    let mut run = start(camera_rig(), signal, None);
    run.connected().await;
    trigger.fire();
    run.peer.expect_close(1001).await;
    run.peer.send(Message::Close(None));
    let (_, slots) = run.ended().await;
    assert_eq!(slots.open(), 0);
}

/// A peer that does not answer our close frame is not waited for: the socket is dropped after
/// the close wait.
#[tokio::test(start_paused = true)]
async fn a_peer_that_ignores_our_close_is_dropped_after_the_close_wait() {
    let (trigger, signal) = shutdown_channel();
    let mut run = start(camera_rig(), signal, None);
    run.connected().await;
    let fired = tokio::time::Instant::now();
    trigger.fire();
    run.peer.expect_close(1001).await;
    let task = run.task;
    tokio::time::timeout(Duration::from_secs(3600), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fired.elapsed(), CLOSE_WAIT);
}

#[tokio::test(start_paused = true)]
async fn a_shutdown_that_was_already_signalled_closes_at_once() {
    let (trigger, signal) = shutdown_channel();
    trigger.fire();
    let mut run = start(camera_rig(), signal, None);
    // The connect sequence watches the stop signal too: nothing is sent before the close.
    run.peer.expect_close(1001).await;
}

/// A stop request during a stalled connect sequence is acted on at once, not after the stalled
/// send times out: when the peer reads again the first thing it gets is the close.
#[tokio::test(start_paused = true)]
async fn shutdown_during_a_stalled_connect_sequence_closes_1001() {
    let (trigger, signal) = shutdown_channel();
    let (w, mut peer) = wire();
    peer.reading.send_replace(false);
    let r = camera_rig();
    let slots = Arc::clone(&r.hub.slots);
    let held = slots.try_acquire(token("t"), 16, 4).unwrap();
    let task = tokio::spawn(run(
        w,
        Arc::clone(&r.hub),
        held,
        "e".to_owned(),
        settings(signal),
        always_valid(),
    ));
    tokio::time::sleep(S).await;
    trigger.fire();
    tokio::time::sleep(S).await;
    peer.reading.send_replace(true);
    peer.expect_close(1001).await;
    peer.send(Message::Close(None));
    tokio::time::timeout(Duration::from_secs(3600), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(slots.open(), 0);
}

/// The same during a `resync`: the peer reads exactly the connect sequence and the `resync`,
/// so the resync's snapshot blocks; the stop request ends it with the close, not the snapshot.
#[tokio::test(start_paused = true)]
async fn shutdown_during_a_resync_closes_1001() {
    let (trigger, signal) = shutdown_channel();
    let (mut w, mut peer) = wire();
    let meter = Arc::new(tokio::sync::Semaphore::new(4));
    w.meter = Some(Arc::clone(&meter));
    let r = camera_rig();
    let hub = Arc::clone(&r.hub);
    let slots = Arc::clone(&hub.slots);
    let held = slots.try_acquire(token("t"), 16, 4).unwrap();
    let s = settings(signal).with_feed_capacity(1);
    let task = tokio::spawn(run(w, hub, held, "e".to_owned(), s, always_valid()));
    for _ in 0..3 {
        peer.json().await;
    }
    // Three changes in one poll overrun a feed of one: the task sees the lag at once, sends the
    // `resync` (the fourth permit), and the first snapshot message blocks for want of a permit.
    for state in [
        LinkState::Backoff,
        LinkState::Connecting,
        LinkState::Streaming,
    ] {
        r.links.set("cam-a", state, 2);
        r.hub.poll_once().await;
    }
    assert_eq!(peer.json().await["type"], "resync");
    tokio::time::sleep(S).await;
    trigger.fire();
    meter.add_permits(1);
    // The next thing the peer gets is the close, not the snapshot.
    peer.expect_close(1001).await;
    peer.send(Message::Close(None));
    tokio::time::timeout(Duration::from_secs(3600), task)
        .await
        .unwrap()
        .unwrap();
}

/// A stuck send is bounded even while a shutdown waits: the close frame is itself under the send
/// timeout, so a peer that never reads cannot hold the socket past it.
#[tokio::test(start_paused = true)]
async fn shutdown_does_not_wait_for_a_peer_that_never_reads() {
    let (trigger, signal) = shutdown_channel();
    let mut run = start(camera_rig(), signal, None);
    run.connected().await;
    run.peer.reading.send_replace(false);
    let fired = tokio::time::Instant::now();
    trigger.fire();
    tokio::time::timeout(Duration::from_secs(3600), run.task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fired.elapsed(), SEND_TIMEOUT);
}

/// A socket that falls behind the feed gets `resync` and a fresh snapshot and stays open; a socket
/// that keeps up gets every message and no `resync`.
#[tokio::test(start_paused = true)]
async fn a_lagging_socket_gets_resync_and_a_snapshot_while_a_fast_one_does_not() {
    let r = camera_rig();
    let hub = Arc::clone(&r.hub);
    let slots = Arc::clone(&hub.slots);
    let signal = ShutdownSignal::never();
    let (slow_wire, mut slow) = wire();
    let (fast_wire, mut fast) = wire();
    let s = settings(signal).with_feed_capacity(2);
    for w in [slow_wire, fast_wire] {
        let held = slots.try_acquire(token("t"), 16, 4).unwrap();
        tokio::spawn(run(
            w,
            Arc::clone(&hub),
            held,
            "e".to_owned(),
            s.clone(),
            always_valid(),
        ));
    }
    for p in [&mut slow, &mut fast] {
        for kind in ["hello", "camera_health", "storage_alert"] {
            assert_eq!(p.json().await["type"], kind);
        }
    }
    // The slow peer stops reading; one change per poll, three polls: more than the capacity.
    slow.reading.send_replace(false);
    for (i, state) in [
        LinkState::Backoff,
        LinkState::Connecting,
        LinkState::Streaming,
        LinkState::Backoff,
    ]
    .into_iter()
    .enumerate()
    {
        r.links.set("cam-a", state, 10 + i64::try_from(i).unwrap());
        let seen = fast.json().await;
        assert_eq!(
            seen["type"], "camera_health",
            "the fast socket missed a change"
        );
        assert_eq!(seen["snapshot"], false);
    }
    assert!(
        fast.pending().is_none(),
        "the fast socket was told to resync"
    );
    // The slow peer reads again: the message it was sending, then `resync`, then the snapshot.
    slow.reading.send_replace(true);
    let mut kinds = Vec::new();
    loop {
        let v = slow.json().await;
        let kind = (
            v["type"].as_str().unwrap().to_owned(),
            v["snapshot"].as_bool(),
        );
        let done = kind == ("storage_alert".to_owned(), Some(true));
        kinds.push(kind);
        if done {
            break;
        }
    }
    let resync = kinds
        .iter()
        .position(|(t, _)| t == "resync")
        .expect("no resync");
    assert_eq!(
        kinds[resync + 1..],
        [
            ("camera_health".to_owned(), Some(true)),
            ("storage_alert".to_owned(), Some(true))
        ],
        "{kinds:?}"
    );
    // Not closed: the next change still arrives, on the new subscription.
    r.links.set("cam-a", LinkState::Streaming, 99);
    let next = slow.json().await;
    assert_eq!(
        (next["type"].as_str(), next["state"].as_str()),
        (Some("camera_health"), Some("streaming"))
    );
    assert_eq!(slots.open(), 2, "a lagging socket was closed");
}

#[tokio::test(start_paused = true)]
async fn the_resync_snapshot_reflects_the_state_after_the_missed_changes() {
    let r = camera_rig();
    let hub = Arc::clone(&r.hub);
    let slots = Arc::clone(&hub.slots);
    let (w, mut peer) = wire();
    let slot = slots.try_acquire(token("t"), 16, 4).unwrap();
    let s = settings(ShutdownSignal::never()).with_feed_capacity(1);
    tokio::spawn(run(
        w,
        Arc::clone(&hub),
        slot,
        "e".to_owned(),
        s,
        always_valid(),
    ));
    for _ in 0..3 {
        peer.json().await;
    }
    peer.reading.send_replace(false);
    r.links.set("cam-a", LinkState::Backoff, 2);
    // Wait for the first push to be in flight, then two more: the receiver now misses messages.
    tokio::time::sleep(POLL_EVERY * 2).await;
    r.links.set("cam-a", LinkState::Connecting, 3);
    tokio::time::sleep(POLL_EVERY * 2).await;
    r.links
        .set("cam-a", LinkState::Degraded(FailureKind::Auth), 4);
    tokio::time::sleep(POLL_EVERY * 2).await;
    peer.reading.send_replace(true);
    let last_camera = loop {
        let v = peer.json().await;
        if v["type"] == "camera_health" && v["snapshot"] == true {
            break v;
        }
    };
    assert_eq!(last_camera["state"], "degraded");
    assert_eq!(last_camera["error_kind"], "auth");
}

// ---- the schema file ------------------------------------------------------------------------

const SCHEMA: &str = include_str!("../../events-ws.schema.json");

/// A validator for the subset of JSON Schema the file uses (no validator crate: the ticket adds no
/// dependency): `$ref` into `$defs`, `oneOf`, `type` (a name or a list), `const`, `enum`,
/// `properties`, `required`, `additionalProperties: false`, `minimum`, `maximum`, `minLength`,
/// `maxLength` and a hex `pattern`. Anything else in a schema node fails loudly, so the file
/// cannot grow a keyword this test silently ignores.
pub(crate) fn validate(
    root: &Value,
    schema: &Value,
    value: &Value,
    at: &str,
) -> Result<(), String> {
    const KNOWN: &[&str] = &[
        "$ref",
        "oneOf",
        "type",
        "const",
        "enum",
        "properties",
        "required",
        "additionalProperties",
        "minimum",
        "maximum",
        "minLength",
        "maxLength",
        "pattern",
        "items",
        "minItems",
        "maxItems",
        "description",
        "title",
        "$schema",
        "$id",
        "$defs",
    ];
    let node = schema
        .as_object()
        .ok_or(format!("{at}: schema is not an object"))?;
    for k in node.keys() {
        if !KNOWN.contains(&k.as_str()) {
            return Err(format!(
                "{at}: the test validator does not know the keyword {k}"
            ));
        }
    }
    if let Some(r) = node.get("$ref") {
        let name = r.as_str().unwrap().strip_prefix("#/$defs/").unwrap();
        return validate(root, &root["$defs"][name], value, at);
    }
    if let Some(any) = node.get("oneOf") {
        let ok = any
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| validate(root, s, value, at).is_ok())
            .count();
        if ok != 1 {
            return Err(format!("{at}: matches {ok} of oneOf, not exactly 1"));
        }
    }
    if let Some(c) = node.get("const").filter(|c| *c != value) {
        return Err(format!("{at}: not the constant {c}"));
    }
    if node
        .get("enum")
        .is_some_and(|e| !e.as_array().unwrap().contains(value))
    {
        return Err(format!("{at}: {value} is not in the enum"));
    }
    if let Some(t) = node.get("type") {
        let names: Vec<&str> = match t {
            Value::String(s) => vec![s.as_str()],
            Value::Array(a) => a.iter().map(|v| v.as_str().unwrap()).collect(),
            _ => return Err(format!("{at}: odd type")),
        };
        let kind = match value {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        };
        if !names.contains(&kind) {
            return Err(format!("{at}: {kind} is not one of {names:?}"));
        }
    }
    if let Some(n) = value.as_i64() {
        if node
            .get("minimum")
            .and_then(Value::as_i64)
            .is_some_and(|m| n < m)
        {
            return Err(format!("{at}: {n} under the minimum"));
        }
        if node
            .get("maximum")
            .and_then(Value::as_i64)
            .is_some_and(|m| n > m)
        {
            return Err(format!("{at}: {n} over the maximum"));
        }
    }
    if let Some(s) = value.as_str() {
        let len = u64::try_from(s.chars().count()).unwrap();
        if node
            .get("minLength")
            .and_then(Value::as_u64)
            .is_some_and(|m| len < m)
        {
            return Err(format!("{at}: too short"));
        }
        if node
            .get("maxLength")
            .and_then(Value::as_u64)
            .is_some_and(|m| len > m)
        {
            return Err(format!("{at}: too long"));
        }
        if node.contains_key("pattern")
            && !(s.len() == 16
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        {
            return Err(format!("{at}: not 16 lowercase hex characters"));
        }
    }
    if let Some(items) = value.as_array() {
        let len = u64::try_from(items.len()).unwrap();
        if node
            .get("minItems")
            .and_then(Value::as_u64)
            .is_some_and(|m| len < m)
        {
            return Err(format!("{at}: too few items"));
        }
        if node
            .get("maxItems")
            .and_then(Value::as_u64)
            .is_some_and(|m| len > m)
        {
            return Err(format!("{at}: too many items"));
        }
        if let Some(item) = node.get("items") {
            for (i, v) in items.iter().enumerate() {
                validate(root, item, v, &format!("{at}[{i}]"))?;
            }
        }
    }
    if let Some(obj) = value.as_object() {
        let props = node.get("properties").and_then(Value::as_object);
        for r in node
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if !obj.contains_key(r.as_str().unwrap()) {
                return Err(format!("{at}: missing {r}"));
            }
        }
        for (k, v) in obj {
            match props.and_then(|p| p.get(k)) {
                Some(s) => validate(root, s, v, &format!("{at}.{k}"))?,
                None if node.get("additionalProperties") == Some(&Value::Bool(false)) => {
                    return Err(format!("{at}: undocumented field {k}"));
                }
                None => {}
            }
        }
    }
    Ok(())
}

/// One of every message the server can build, in every shape the wire form has.
fn samples() -> Vec<Outbound> {
    let mut out = vec![
        Outbound::Hello {
            epoch: epoch_text([1, 2, 3, 4, 5, 6, 7, 8]),
            server_time: 1_764_410_000_123,
        },
        Outbound::Resync {
            reason: ResyncReason::Lagged,
        },
    ];
    for state in [
        CameraState::Streaming,
        CameraState::Connecting,
        CameraState::Backoff,
        CameraState::Degraded,
        CameraState::Unsupervised,
        CameraState::Removed,
    ] {
        out.push(Outbound::CameraHealth(camera_health(false, state)));
        out.push(Outbound::CameraHealth(CameraHealth {
            since: None,
            attempts: None,
            ..camera_health(true, state)
        }));
    }
    for kind in [
        FailureKindDto::Timeout,
        FailureKindDto::Refused,
        FailureKindDto::Auth,
        FailureKindDto::Protocol,
        FailureKindDto::Denied,
        FailureKindDto::Other,
    ] {
        out.push(Outbound::CameraHealth(CameraHealth {
            error_kind: Some(kind),
            ..camera_health(false, CameraState::Degraded)
        }));
    }
    for state in [
        ArchiveStateDto::Available,
        ArchiveStateDto::Full,
        ArchiveStateDto::Unavailable,
    ] {
        for cause in [
            None,
            Some(UnavailableCauseDto::Missing),
            Some(UnavailableCauseDto::SameFilesystem),
            Some(UnavailableCauseDto::ReadOnly),
            Some(UnavailableCauseDto::NoMarker),
            Some(UnavailableCauseDto::MoveFailures),
            Some(UnavailableCauseDto::Unusable),
            Some(UnavailableCauseDto::ProbeFailed),
            Some(UnavailableCauseDto::Other),
        ] {
            for last_error in [
                None,
                Some(TickErrorDto::HotVolume),
                Some(TickErrorDto::Index),
                Some(TickErrorDto::Plan),
                Some(TickErrorDto::Other),
            ] {
                out.push(Outbound::StorageAlert(StorageAlert {
                    snapshot: false,
                    hot: tier(Some(true), Some(100), Some(0)),
                    archive: ArchiveAlert {
                        tier: tier(None, None, None),
                        state,
                        unavailable_cause: cause,
                    },
                    last_error,
                }));
            }
        }
    }
    out.extend(event_samples());
    out
}

/// An event DTO of every kind and end reason, open and closed, with one and all sources.
fn event_dtos() -> Vec<EventDto> {
    let mut out = Vec::new();
    for kind in EventKind::ALL.into_iter().filter(|k| k.is_event_kind()) {
        for end in [None]
            .into_iter()
            .chain(EndReason::ALL.into_iter().map(Some))
        {
            for sources in [vec![EventSource::Cgi], EventSource::ALL.to_vec()] {
                let sources = sources
                    .into_iter()
                    .fold(EventSources::EMPTY, EventSources::with);
                let end = match end {
                    None => EventEnd::Open,
                    Some(reason) => EventEnd::Closed {
                        at: UnixMs::new(1_700_000_005_000).unwrap(),
                        reason,
                    },
                };
                for (verdict, ..) in crate::tests::events_fake::VERDICTS {
                    // Only `motion` is judged: the core refuses the rest.
                    let e = Event::new(EventParts {
                        id: EventId::new(u64::try_from(i64::MAX).unwrap()).unwrap(),
                        camera: CameraId::new(&"c".repeat(32)).unwrap(),
                        kind,
                        sources,
                        started_at: UnixMs::new(1_700_000_000_000).unwrap(),
                        end,
                        updated_at: UnixMs::new(1_700_000_000_000).unwrap(),
                        verdict,
                    });
                    out.extend(e.ok().as_ref().map(EventDto::from_event));
                }
            }
        }
    }
    // 7 kinds with no verdict and `motion` with 6; 6 ends; 2 source sets.
    assert_eq!(out.len(), (7 + 6) * 6 * 2);
    out
}

/// `snapshot` (empty, partial, full part) and `event` (every change over every DTO).
fn event_samples() -> Vec<Outbound> {
    let dtos = event_dtos();
    let mut out = vec![
        Outbound::Snapshot {
            seq: 0,
            events: Vec::new(),
            more: false,
        },
        Outbound::Snapshot {
            seq: u64::MAX / 2,
            events: dtos.iter().take(SNAPSHOT_PART).cloned().collect(),
            more: true,
        },
    ];
    for change in [ChangeDto::Opened, ChangeDto::Updated, ChangeDto::Closed] {
        for dto in &dtos {
            out.push(Outbound::Event {
                seq: 42,
                change,
                event: dto.clone(),
            });
        }
    }
    out
}

/// The `type` of each message, with no wildcard: a new variant does not compile until it is named
/// here, and [`the_schema_and_the_rust_types_list_the_same_messages`] then checks the file.
fn type_name(m: &Outbound) -> &'static str {
    match m {
        Outbound::Hello { .. } => "hello",
        Outbound::CameraHealth(_) => "camera_health",
        Outbound::StorageAlert(_) => "storage_alert",
        Outbound::Resync { .. } => "resync",
        Outbound::Snapshot { .. } => "snapshot",
        Outbound::Event { .. } => "event",
    }
}

#[test]
fn every_message_the_rust_types_build_validates_against_the_schema_file() {
    let root: Value = serde_json::from_str(SCHEMA).unwrap();
    for m in samples() {
        let text = encode(&m).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        validate(&root, &root, &value, "$").unwrap_or_else(|e| panic!("{e}: {text}"));
    }
}

#[test]
fn the_schema_and_the_rust_types_list_the_same_messages() {
    let root: Value = serde_json::from_str(SCHEMA).unwrap();
    let mut in_schema: Vec<String> = root["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let name = r["$ref"]
                .as_str()
                .unwrap()
                .strip_prefix("#/$defs/")
                .unwrap();
            root["$defs"][name]["properties"]["type"]["const"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    in_schema.sort();
    let mut in_rust: Vec<String> = samples().iter().map(|m| type_name(m).to_owned()).collect();
    in_rust.sort();
    in_rust.dedup();
    assert_eq!(in_schema, in_rust);
    // Every definition is reachable from `oneOf` or is a shared piece the others reference.
    for (name, def) in root["$defs"].as_object().unwrap() {
        let is_message = def["properties"]["type"]["const"].is_string();
        let listed = in_schema.iter().any(|t| t == name);
        assert!(
            !is_message || listed,
            "{name} is a message the schema's oneOf does not list"
        );
    }
}

fn last_storage_alert() -> Outbound {
    samples()
        .into_iter()
        .rev()
        .find(|m| type_name(m) == "storage_alert")
        .unwrap()
}

/// The validator rejects what the file forbids; without this a validator that accepts anything
/// would make the tests above pass.
#[test]
fn the_schema_rejects_malformed_messages() {
    let root: Value = serde_json::from_str(SCHEMA).unwrap();
    let good = serde_json::from_str::<Value>(&encode(&samples()[2]).unwrap()).unwrap();
    assert!(validate(&root, &root, &good, "$").is_ok());
    let mut rows: Vec<(&str, Value)> = Vec::new();
    let with = |f: &dyn Fn(&mut Value)| {
        let mut v = good.clone();
        f(&mut v);
        v
    };
    rows.push(("wrong version", with(&|v| v["v"] = json!(2))));
    rows.push(("unknown type", with(&|v| v["type"] = json!("subscribe"))));
    rows.push(("extra field", with(&|v| v["note"] = json!("x"))));
    rows.push((
        "missing field",
        with(&|v| {
            v.as_object_mut().unwrap().remove("camera");
        }),
    ));
    rows.push(("bad state", with(&|v| v["state"] = json!("running"))));
    rows.push((
        "long camera id",
        with(&|v| v["camera"] = json!("x".repeat(33))),
    ));
    rows.push(("a sequence number", with(&|v| v["seq"] = json!(1))));
    rows.push(("string snapshot", with(&|v| v["snapshot"] = json!("yes"))));
    rows.push((
        "bad epoch",
        json!({"v":1,"type":"hello","epoch":"XYZ","server_time":1}),
    ));
    rows.push((
        "bad resync reason",
        json!({"v":1,"type":"resync","reason":"because"}),
    ));
    rows.push(("percent over 100", {
        let mut v = serde_json::from_str::<Value>(&encode(&last_storage_alert()).unwrap()).unwrap();
        v["hot"]["free_percent"] = json!(101);
        v
    }));
    rows.push(("extra tier field", {
        let mut v = serde_json::from_str::<Value>(&encode(&last_storage_alert()).unwrap()).unwrap();
        v["archive"]["path"] = json!("/srv/x");
        v
    }));
    let event = |f: &dyn Fn(&mut Value)| {
        let m = Outbound::Event {
            seq: 1,
            change: ChangeDto::Updated,
            event: event_dtos().remove(0),
        };
        let mut v = serde_json::from_str::<Value>(&encode(&m).unwrap()).unwrap();
        f(&mut v["event"]);
        v
    };
    assert!(validate(&root, &root, &event(&|_| ()), "$").is_ok());
    rows.push(("a null verdict", event(&|e| e["verdict"] = Value::Null)));
    rows.push(("free text", event(&|e| e["filter_reason"] = json!("wind"))));
    for field in ["verdict", "filter_reason"] {
        let v = event(&|e| {
            e.as_object_mut().unwrap().remove(field);
        });
        rows.push(("a missing verdict field", v));
    }
    for (name, v) in rows {
        assert!(
            validate(&root, &root, &v, "$").is_err(),
            "{name} was accepted: {v}"
        );
    }
}

// ---- settings and constants -----------------------------------------------------------------

#[test]
fn a_per_principal_cap_above_the_global_cap_is_lowered_to_it() {
    let clock: Arc<dyn Clock + Send + Sync> = Arc::new(FixedClock(0));
    let s = EventSocketSettings::new(2, 5, ShutdownSignal::never(), Arc::clone(&clock));
    assert_eq!((s.max_connections, s.per_principal), (2, 2));
    let s = EventSocketSettings::new(16, 4, ShutdownSignal::never(), clock);
    assert_eq!((s.max_connections, s.per_principal), (16, 4));
    assert_eq!(s.feed_capacity, DEFAULT_FEED_CAPACITY);
    assert_eq!(s.with_feed_capacity(7).feed_capacity, 7);
}

/// EQUIVALENT MUTANTS (named, not killed): (1) deleting the `read_buffer_size`,
/// `write_buffer_size` and `max_write_buffer_size` calls in `events_ws`. They only size memory:
/// every send is awaited alone and flushed, so no observable byte or close code changes, and the
/// library offers no way to read its configuration back. (2) Rewriting the `let ... else` that
/// refuses an upgrade without settings into an equivalent `match`. The values are pinned here
/// instead, and the behaviour that does depend on the config (sizes, masking) is tested through
/// the socket.
///
/// ADR 0007 section 9 numbers. The library does not let a test read its configuration back, so
/// the values are pinned here and the behaviour they cause is tested through the socket (the
/// `1009` and `1008` rows, the unmasked-frame row).
#[test]
fn the_socket_limits_are_the_adr_numbers() {
    assert_eq!(super::MAX_INBOUND, 125);
    assert_eq!(super::WRITE_BUFFER, 4 * 1024);
    assert_eq!(super::MAX_WRITE_BUFFER, 16 * 1024);
    assert_eq!(super::READ_BUFFER, 4 * 1024);
    assert_eq!(MAX_OUTBOUND_BYTES, 4 * 1024);
    assert_eq!(SEND_TIMEOUT, 5 * S);
    // A stalled peer cannot grow the write buffer past one message plus the buffer.
    const { assert!(super::MAX_WRITE_BUFFER >= super::WRITE_BUFFER + MAX_OUTBOUND_BYTES) };
}

// ---- the handler over a loopback listener ---------------------------------------------------

mod handler {
    use std::net::SocketAddr;

    use axum::Router;
    use axum::extract::{Extension, Request};
    use axum::middleware::{self, Next};
    use axum::routing::get;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use wardenlens_core::user::Role;

    use super::*;
    use crate::auth::Caller;
    use crate::events_ws::events_ws;

    /// The handler behind a stand-in for the authentication layer: the caller is the token named
    /// by the `x-test-who` header.
    async fn as_caller(mut req: Request, next: Next) -> axum::response::Response {
        let who = req
            .headers()
            .get("x-test-who")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("nobody")
            .to_owned();
        // The one caller named `nostart` reaches the handler without the layer's `LookupStart`.
        if who != "nostart" {
            req.extensions_mut()
                .insert(crate::revalidation::LookupStart(tokio::time::Instant::now()));
        }
        req.extensions_mut().insert(Caller::Token {
            role: Role::Viewer,
            id: who,
        });
        next.run(req).await
    }

    async fn serve(rig: &Rig, settings: Option<EventSocketSettings>) -> SocketAddr {
        serve_with(rig, settings, true).await
    }

    async fn serve_with(
        rig: &Rig,
        settings: Option<EventSocketSettings>,
        checker: bool,
    ) -> SocketAddr {
        let mut app = Router::new()
            .route("/ws", get(events_ws::<Dir, Links, Stor>))
            .with_state(Arc::clone(&rig.hub))
            .layer(middleware::from_fn(as_caller));
        if let Some(s) = settings {
            app = app.layer(Extension(s));
        }
        if checker {
            app = app.layer(Extension(always_valid().checker));
        }
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        addr
    }

    struct Reply {
        status: u16,
        retry_after: Option<String>,
        stream: TcpStream,
        rest: Vec<u8>,
    }

    async fn upgrade(addr: SocketAddr, who: &str) -> Reply {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "GET /ws HTTP/1.1\r\nHost: test\r\nx-test-who: {who}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        let end = loop {
            let mut chunk = [0_u8; 1024];
            let n = stream.read(&mut chunk).await.unwrap();
            assert!(n > 0, "closed before a reply head");
            buf.extend_from_slice(&chunk[..n]);
            if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break end.saturating_add(4);
            }
        };
        let head = String::from_utf8(buf[..end].to_vec()).unwrap();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        let retry_after = head
            .lines()
            .find_map(|l| l.strip_prefix("retry-after: "))
            .map(str::to_owned);
        Reply {
            status,
            retry_after,
            stream,
            rest: buf[end..].to_vec(),
        }
    }

    fn settings(max: usize, per: usize) -> EventSocketSettings {
        EventSocketSettings::new(max, per, ShutdownSignal::never(), Arc::new(FixedClock(7)))
    }

    /// The first server frame after the `101`: the hello.
    async fn first_text(r: &mut Reply) -> Value {
        loop {
            if r.rest.len() >= 2 {
                let len = usize::from(r.rest[1] & 0x7f);
                if r.rest.len() >= 2 + len {
                    return serde_json::from_slice(&r.rest[2..2 + len]).unwrap();
                }
            }
            let mut chunk = [0_u8; 1024];
            let n = r.stream.read(&mut chunk).await.unwrap();
            assert!(n > 0, "closed before the hello");
            r.rest.extend_from_slice(&chunk[..n]);
        }
    }

    #[tokio::test]
    async fn the_handler_upgrades_and_says_hello_with_the_hubs_epoch() {
        let rig = rig();
        let addr = serve(&rig, Some(settings(2, 1))).await;
        let mut r = upgrade(addr, "a").await;
        assert_eq!(r.status, 101);
        let hello = first_text(&mut r).await;
        assert_eq!(
            hello,
            json!({"v":1,"type":"hello","epoch":"0123456789abcdef","server_time":7})
        );
        assert_eq!(rig.hub.slots.open(), 1);
    }

    /// The next server text frame (7-bit or 16-bit length), consumed from what was read so far.
    async fn next_frame(r: &mut Reply) -> Value {
        loop {
            if r.rest.len() >= 2 {
                let (head, len) = match r.rest[1] & 0x7f {
                    126 if r.rest.len() >= 4 => (
                        4_usize,
                        usize::from(u16::from_be_bytes([r.rest[2], r.rest[3]])),
                    ),
                    126 => (usize::MAX, 0),
                    n => (2, usize::from(n)),
                };
                let end = head.saturating_add(len);
                if head != usize::MAX && r.rest.len() >= end {
                    let v = serde_json::from_slice(&r.rest[head..end]).unwrap();
                    r.rest.drain(..end);
                    return v;
                }
            }
            let mut chunk = [0_u8; 1024];
            let n = r.stream.read(&mut chunk).await.unwrap();
            assert!(n > 0, "closed before the next frame");
            r.rest.extend_from_slice(&chunk[..n]);
        }
    }

    /// The events port the router was given reaches the socket the handler upgrades: the open
    /// events arrive as `snapshot` after the storage state, and a transition as `event`.
    #[tokio::test]
    async fn the_routers_events_port_feeds_the_upgraded_socket() {
        use crate::events::EventSettings;
        use crate::tests::events_fake::{FakeEvents, event};
        let rig = rig();
        let events = FakeEvents::new();
        events.publish(
            wardenlens_core::events::Change::Opened,
            event(5, "cam-a", EventKind::Motion, 1_700_000_000_000, None),
        );
        let app = Router::new()
            .route("/ws", get(events_ws::<Dir, Links, Stor>))
            .with_state(Arc::clone(&rig.hub))
            .layer(middleware::from_fn(as_caller))
            .layer(Extension(settings(2, 1)))
            .layer(Extension(EventSettings::new(events.clone())))
            .layer(Extension(always_valid().checker));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let mut r = upgrade(addr, "a").await;
        assert_eq!(r.status, 101);
        let mut types = Vec::new();
        loop {
            let v = next_frame(&mut r).await;
            let t = v["type"].as_str().unwrap().to_owned();
            let done = t == "snapshot";
            if done {
                assert_eq!(v["seq"], 1);
                assert_eq!(v["events"][0]["id"], 5);
            }
            types.push(t);
            if done {
                break;
            }
        }
        assert_eq!(types, ["hello", "storage_alert", "snapshot"]);
        events.publish(
            wardenlens_core::events::Change::Closed,
            event(
                5,
                "cam-a",
                EventKind::Motion,
                1_700_000_000_000,
                Some(1_700_000_001_000),
            ),
        );
        let v = next_frame(&mut r).await;
        assert_eq!(
            (v["type"].as_str(), v["change"].as_str()),
            (Some("event"), Some("closed"))
        );
    }

    #[tokio::test]
    async fn a_hub_with_no_epoch_refuses_to_upgrade_and_takes_no_slot() {
        let rig = rig_with_epoch(None);
        let addr = serve(&rig, Some(settings(2, 1))).await;
        assert_eq!(upgrade(addr, "a").await.status, 500);
        assert_eq!(rig.hub.slots.open(), 0);
    }

    #[tokio::test]
    async fn a_router_without_settings_refuses_to_upgrade_and_takes_no_slot() {
        let rig = rig();
        let addr = serve(&rig, None).await;
        assert_eq!(upgrade(addr, "a").await.status, 503);
        assert_eq!(rig.hub.slots.open(), 0);
    }

    /// With no way to re-validate a socket would never learn its credential was revoked: refuse
    /// (fail closed), and take no slot.
    #[tokio::test]
    async fn a_router_without_a_revalidator_refuses_to_upgrade_and_takes_no_slot() {
        let rig = rig();
        let addr = serve_with(&rig, Some(settings(2, 1)), false).await;
        assert_eq!(upgrade(addr, "a").await.status, 503);
        assert_eq!(rig.hub.slots.open(), 0);
    }

    /// Without the layer's `LookupStart` the handler cannot count `L`: fail closed like a missing
    /// caller (the `Extension` extractor answers `500`), and take no slot.
    #[tokio::test]
    async fn a_request_without_the_lookup_start_is_refused_and_takes_no_slot() {
        let rig = rig();
        let addr = serve(&rig, Some(settings(2, 1))).await;
        assert_eq!(upgrade(addr, "nostart").await.status, 500);
        assert_eq!(rig.hub.slots.open(), 0);
        assert_eq!(upgrade(addr, "a").await.status, 101);
    }

    #[tokio::test]
    async fn the_caps_answer_429_then_503_with_retry_after_and_a_refusal_holds_no_slot() {
        let rig = rig();
        let addr = serve(&rig, Some(settings(2, 1))).await;
        let a = upgrade(addr, "a").await;
        assert_eq!(a.status, 101);
        let again = upgrade(addr, "a").await;
        assert_eq!(
            (again.status, again.retry_after.as_deref()),
            (429, Some("5"))
        );
        let b = upgrade(addr, "b").await;
        assert_eq!(b.status, 101);
        let c = upgrade(addr, "c").await;
        assert_eq!((c.status, c.retry_after.as_deref()), (503, Some("5")));
        assert_eq!(rig.hub.slots.open(), 2, "a refusal took a slot");
        // Closing a socket frees exactly its slot: wait on the condition, not on a clock.
        drop(a);
        let mut freed = false;
        for _ in 0..10_000 {
            if rig.hub.slots.open() == 1 {
                freed = true;
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(freed, "closing a socket never freed its slot");
        let c = upgrade(addr, "c").await;
        assert_eq!(c.status, 101);
        assert_eq!(upgrade(addr, "d").await.status, 503);
        drop(b);
    }
}

/// A failing send is the end of the socket, at once: not a missed message to carry on after.
#[tokio::test(start_paused = true)]
async fn a_send_that_fails_ends_the_socket_at_once() {
    let mut run = start(camera_rig(), ShutdownSignal::never(), None);
    run.connected().await;
    let Running {
        peer,
        task,
        rig,
        slots,
    } = run;
    let Peer {
        to_server,
        from_server,
        reading,
    } = peer;
    drop(from_server);
    rig.links.set("cam-a", LinkState::Backoff, 2);
    tokio::time::timeout(POLL_EVERY * 3, task)
        .await
        .expect("a failed send did not end the socket")
        .unwrap();
    assert_eq!(slots.open(), 0);
    drop((to_server, reading));
}

/// A feed that closes ends the socket with `1001`.
#[tokio::test(start_paused = true)]
async fn a_closed_feed_closes_the_socket_with_1001() {
    let mut run = start(camera_rig(), ShutdownSignal::never(), None);
    run.connected().await;
    run.rig.hub.close_feed();
    run.peer.expect_close(1001).await;
}

/// A stop request outranks everything else that is ready: with changes waiting on the feed and a
/// shutdown signalled, the first thing the peer gets is the close, never a pushed change.
#[tokio::test(start_paused = true)]
async fn shutdown_outranks_a_feed_that_is_ready() {
    for trial in 0..16 {
        let r = rig();
        for i in 0..6 {
            r.add_camera(&format!("c{i}"), LinkState::Streaming);
        }
        let (trigger, signal) = shutdown_channel();
        let mut run = start(r, signal, None);
        assert_eq!(run.peer.json().await["type"], "hello");
        for _ in 0..6 {
            assert_eq!(run.peer.json().await["type"], "camera_health");
        }
        assert_eq!(run.peer.json().await["type"], "storage_alert");
        for i in 0..6 {
            run.rig.links.set(&format!("c{i}"), LinkState::Backoff, 2);
        }
        run.rig.hub.poll_once().await;
        trigger.fire();
        match run.peer.next().await {
            Some(Message::Close(Some(f))) => assert_eq!(f.code, 1001, "trial {trial}"),
            other => panic!("trial {trial}: a ready change was sent before the close: {other:?}"),
        }
    }
}

/// ERR-4: a connecting socket that gives up waiting for the poll (another poll holds the lock and
/// its own would run past the bound) says so, once per sample, and still gets its hello and the
/// last snapshot.
#[tokio::test(start_paused = true)]
async fn a_connect_that_cannot_get_a_fresh_poll_counts_the_timeout_and_still_connects() {
    let r = camera_rig();
    r.hub.poll_once().await;
    *r.dir.hang.lock().unwrap() = true;
    r.stor.hang(true);
    // A poll already running holds the lock for both ports' bounds (4 s).
    let hub = Arc::clone(&r.hub);
    tokio::spawn(async move { hub.poll_once().await });
    tokio::task::yield_now().await;
    let mut run = start(r, ShutdownSignal::never(), None);
    let began = tokio::time::Instant::now();
    assert_eq!(run.peer.json().await["type"], "hello");
    assert_eq!(began.elapsed(), super::hub::POLL_TIMEOUT * 3);
    assert_eq!(run.rig.hub.connect_timeout_count(), 1);
    // The snapshot is the last completed poll's: the camera and the storage state.
    assert_eq!(run.peer.json().await["type"], "camera_health");
    assert_eq!(run.peer.json().await["type"], "storage_alert");
}

mod events;
mod events_adversary_313;
mod revalidation;
mod verdicts;
