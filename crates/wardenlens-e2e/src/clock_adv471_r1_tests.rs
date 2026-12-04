//! Adversary round 1 of #471: a target that detaches while `follow` is busy with another target.

use super::*;
use crate::testkit::{ok, scripted_peer};

fn err_reply(cmd: &Value, code: i64, message: &str) -> Value {
    json!({"id": cmd["id"], "error": {"code": code, "message": message}})
}

/// `follow` snapshots the sessions, then syncs them one by one. S2 detaches (the monitor's
/// `Target.detachedFromTarget` handler calls `forget`) while S1 is being synced, i.e. after the snapshot
/// and before S2's turn. The documented contract: "A target that detached while this ran (its entry is
/// gone) is not an error", and a detached target is no longer followed.
#[tokio::test]
async fn a_target_that_detaches_while_another_is_synced_is_not_an_error_and_stays_forgotten() {
    let layers = Layers::new();
    let l = layers.clone();
    let (cdp, peer) = scripted_peer(move |cmd| {
        let session = cmd["sessionId"].as_str().unwrap_or("");
        if cmd["method"] == "Page.addScriptToEvaluateOnNewDocument" {
            if session == "S2" && l.page_clock().ms() != START_UNIX_MS {
                return vec![err_reply(cmd, -32001, "Session with given id not found.")];
            }
            if session == "S1" && l.page_clock().ms() != START_UNIX_MS {
                // S2's target goes away while S1 is replaced.
                l.page_clock().forget("S2");
            }
            return vec![ok(cmd, &json!({"identifier": format!("{session}-x")}))];
        }
        if session == "S2" {
            return vec![err_reply(cmd, -32001, "Session with given id not found.")];
        }
        vec![ok(cmd, &json!({}))]
    });
    sync_target(&cdp, &layers, "S1").await.unwrap();
    sync_target(&cdp, &layers, "S2").await.unwrap();
    let first = follow(&cdp, &layers, START_UNIX_MS + 1).await;
    let followed = layers.page_clock().sessions();
    let second = follow(&cdp, &layers, START_UNIX_MS + 2).await;
    peer.finish(&cdp);
    assert!(
        first.is_ok() && followed == ["S1"] && second.is_ok(),
        "first advance: {first:?}; followed after it: {followed:?}; the next advance: {second:?}"
    );
}
