//! The verdict on the event socket (#821, ADR 0017 sections 6 to 8): a change reaches a connected
//! socket as `updated`, also for a closed event, and a (re)connecting one finds the current verdict
//! in the snapshot. Over the fake wire and a fake events port, tokio's paused clock.

use serde_json::{Value, json};

use super::events::start_with;
use super::*;
use crate::tests::events_fake::{FakeEvents, VERDICTS, event, judged};
use wardenlens_core::events::{FilterReason, Verdict as Judgement};

const T0: i64 = 1_700_000_000_000;
const END: i64 = T0 + 2_000;

fn motion(id: u64, end: Option<i64>, verdict: Judgement) -> Event {
    judged(event(id, "cam-a", EventKind::Motion, T0, end), verdict)
}

/// The id and the two verdict fields of an event record.
fn verdict_of(record: &Value) -> Value {
    json!([record["id"], record["verdict"], record["filter_reason"]])
}

fn verdicts_of(snapshot: &Value) -> Vec<Value> {
    let events = snapshot["events"].as_array().unwrap();
    events.iter().map(verdict_of).collect()
}

const STREAK: Judgement = Judgement::Filtered(FilterReason::Streak);

/// Every change the core allows, for an open and for a closed event: one `updated` with the same
/// id, the new verdict and the end as it was.
#[tokio::test(start_paused = true)]
async fn every_change_of_a_verdict_is_an_update_of_the_same_event_open_or_closed() {
    let events = FakeEvents::new();
    let mut run = start_with(camera_rig(), Some(&events), None);
    run.connected_with_events().await;
    let mut id = 0;
    for end in [None, Some(END)] {
        for (from, ..) in VERDICTS {
            for (to, verdict, reason) in
                VERDICTS.into_iter().filter(|(to, ..)| from.may_become(*to))
            {
                id += 1;
                events.publish(Change::Opened, motion(id, None, from));
                assert_eq!(run.peer.json().await["change"], "opened");
                if end.is_some() {
                    events.publish(Change::Closed, motion(id, end, from));
                    assert_eq!(run.peer.json().await["change"], "closed");
                }
                let seq = events.publish(Change::Updated, motion(id, end, to));
                let v = run.peer.json().await;
                assert_eq!(
                    v,
                    json!({"v": 1, "type": "event", "seq": seq, "change": "updated", "event": {
                        "id": id, "camera": "cam-a", "kind": "motion", "sources": ["onvif"],
                        "started_at": T0, "ended_at": end,
                        "end_reason": end.map(|_| "stopped"), "truncated": false,
                        "verdict": verdict, "filter_reason": reason}}),
                    "{from:?} to {to:?}"
                );
            }
        }
    }
    // Pending to 6, none to 1, each of the 4 filtered ones to 2 and one of them to another; open and closed.
    assert_eq!(id, (6 + 1 + 4 * 2 + 1) * 2);
    assert!(run.peer.pending().is_none());
}

/// Verdicts that change faster than the socket reads are neither merged nor reordered.
#[tokio::test(start_paused = true)]
async fn a_burst_of_verdicts_arrives_whole_and_in_order() {
    let events = FakeEvents::new();
    let mut run = start_with(camera_rig(), Some(&events), None);
    run.connected_with_events().await;
    events.publish(Change::Opened, motion(1, None, Judgement::Pending));
    events.publish(Change::Updated, motion(1, None, STREAK));
    events.publish(Change::Closed, motion(1, Some(END), STREAK));
    events.publish(Change::Updated, motion(1, Some(END), Judgement::Real));
    for (seq, change, verdict, ended) in [
        (1, "opened", "pending", None),
        (2, "updated", "filtered", None),
        (3, "closed", "filtered", Some(END)),
        (4, "updated", "real", Some(END)),
    ] {
        let v = run.peer.json().await;
        assert_eq!(
            json!([
                v["seq"],
                v["change"],
                v["event"]["verdict"],
                v["event"]["ended_at"]
            ]),
            json!([seq, change, verdict, ended])
        );
    }
    assert!(run.peer.pending().is_none());
}

/// The snapshot has every open event, the filtered ones too, and a client that reconnects finds
/// the verdict of now.
#[tokio::test(start_paused = true)]
async fn a_reconnecting_client_gets_the_current_verdict_in_the_snapshot() {
    let events = FakeEvents::new();
    for (id, (verdict, ..)) in (1..).zip(VERDICTS) {
        events.publish(Change::Opened, motion(id, None, verdict));
    }
    let mut first = start_with(camera_rig(), Some(&events), None);
    let snapshot = first.connected_with_events().await;
    let want: Vec<Value> = (1..)
        .zip(VERDICTS)
        .map(|(id, (_, verdict, reason))| json!([id, verdict, reason]))
        .collect();
    assert_eq!(verdicts_of(&snapshot), want);
    drop(first);

    events.publish(Change::Updated, motion(2, None, STREAK));
    events.publish(Change::Updated, motion(4, None, Judgement::Real));
    let mut second = start_with(camera_rig(), Some(&events), None);
    let snapshot = second.connected_with_events().await;
    let now = verdicts_of(&snapshot);
    assert_eq!(now.len(), 7);
    assert_eq!(now[1], json!([2, "filtered", "streak"]));
    assert_eq!(now[3], json!([4, "real", null]));
    // The next change follows the snapshot; what it holds already is not repeated.
    let seq = events.publish(Change::Updated, motion(2, None, Judgement::None));
    let v = second.peer.json().await;
    assert_eq!(v["seq"], seq);
    assert!(snapshot["seq"].as_u64().unwrap() < seq);
    assert_eq!(verdict_of(&v["event"]), json!([2, "none", null]));
}

/// A socket that lags over verdict changes gets the open events with their verdict of now; for the
/// closed one the list with `show=all` tells that it is filtered, where the default omits it.
#[tokio::test(start_paused = true)]
async fn a_lagging_client_learns_every_verdict_it_missed() {
    let events = FakeEvents::with_capacity(2);
    let mut run = start_with(camera_rig(), Some(&events), None);
    run.connected_with_events().await;
    for id in [1, 2] {
        events.publish(Change::Opened, motion(id, None, Judgement::Pending));
        assert_eq!(run.peer.json().await["event"]["verdict"], "pending");
    }
    // Missed: four transitions with no await between them.
    events.publish(Change::Closed, motion(1, Some(END), Judgement::Pending));
    events.publish(Change::Updated, motion(1, Some(END), STREAK));
    events.publish(Change::Updated, motion(2, None, STREAK));
    events.publish(Change::Updated, motion(2, None, Judgement::Real));
    assert_eq!(run.peer.json().await["type"], "resync");
    run.peer.json().await; // camera_health
    run.peer.json().await; // storage_alert
    let snapshot = run.peer.json().await;
    assert_eq!(snapshot["type"], "snapshot");
    assert_eq!(verdicts_of(&snapshot), [json!([2, "real", null])]);

    let (app, auth) = crate::tests::events::app(Some(&events));
    let (_, body) = crate::tests::events::get(&app, &auth, "?show=all").await;
    let all: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        verdicts_of(&all),
        [json!([2, "real", null]), json!([1, "filtered", "streak"])]
    );
    let (_, body) = crate::tests::events::get(&app, &auth, "").await;
    assert_eq!(crate::tests::events::ids(&body), [2]);
}

/// REST and the socket (message and snapshot) spell one event alike, whatever its verdict.
#[tokio::test(start_paused = true)]
async fn the_list_the_message_and_the_snapshot_have_the_same_object() {
    for (verdict, ..) in VERDICTS {
        let events = FakeEvents::new();
        let mut live = start_with(camera_rig(), Some(&events), None);
        live.connected_with_events().await;
        events.publish(Change::Opened, motion(1, None, verdict));
        let message = live.peer.json().await;
        let mut late = start_with(camera_rig(), Some(&events), None);
        let snapshot = late.connected_with_events().await;
        let (app, auth) = crate::tests::events::app(Some(&events));
        let (_, body) = crate::tests::events::get(&app, &auth, "?show=all").await;
        let list: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(message["event"], list["events"][0], "{verdict:?}");
        assert_eq!(snapshot["events"][0], list["events"][0], "{verdict:?}");
    }
}
