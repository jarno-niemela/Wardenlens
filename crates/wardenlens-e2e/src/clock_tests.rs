//! Unit tests of `clock`: what the sources are built from. What the scripts do in a page is measured in
//! Chrome (`tests/determinism_clock.rs`, `tests/determinism_random.rs`).

use super::*;

#[test]
fn the_markers_are_present_exactly_once() {
    assert_eq!(CLOCK.matches(MS_MARKER).count(), 1);
    assert_eq!(RANDOM.matches(SEED_MARKER).count(), 1);
}

#[test]
fn the_instant_replaces_its_marker_as_a_number() {
    let src = clock_source(1_768_478_400_000);
    assert!(
        src.contains("var MS = 1768478400000;"),
        "{}",
        &src[..900.min(src.len())]
    );
    assert!(!src.contains(MS_MARKER));
}

#[test]
fn an_instant_a_date_cannot_hold_is_clamped_to_the_ends_of_time() {
    assert!(clock_source(i64::MAX).contains("var MS = 8640000000000000;"));
    assert!(clock_source(i64::MIN).contains("var MS = -8640000000000000;"));
}

#[test]
fn the_seed_replaces_its_marker() {
    let src = random_source(RANDOM_SEED);
    assert!(src.contains(&format!("var SEED = {RANDOM_SEED};")));
    assert!(!src.contains(SEED_MARKER));
}

#[test]
fn a_new_page_clock_starts_at_the_fake_clocks_start() {
    assert_eq!(PageClock::default().ms(), START_UNIX_MS);
    let c = PageClock::at(5);
    assert_eq!(c.ms(), 5);
    c.set(9);
    assert_eq!(c.ms(), 9);
}

#[test]
fn a_target_is_followed_until_it_detaches() {
    let c = PageClock::default();
    assert!(c.sessions().is_empty());
    let first = c.register("S1").unwrap();
    let again = c.register("S1").unwrap();
    assert!(Arc::ptr_eq(&first, &again), "one entry per target");
    c.register("S2").unwrap();
    assert_eq!(c.sessions(), ["S1", "S2"]);
    assert!(c.is_registered("S1"));
    c.forget("S1");
    assert!(!c.is_registered("S1"));
    assert_eq!(c.sessions(), ["S2"]);
    c.forget("never-seen");
    assert_eq!(c.sessions(), ["S2"]);
}

/// A detach that is handled before the set-up reaches the clock step keeps the target out for good: a
/// session id is never reused, so the entry must not be made again.
#[test]
fn a_session_that_detached_cannot_be_registered_again() {
    let c = PageClock::default();
    c.forget("S1");
    assert!(c.register("S1").is_none());
    assert!(c.existing("S1").is_none());
    assert!(c.sessions().is_empty());
    assert!(c.register("S2").is_some());
}

#[test]
fn looking_a_target_up_never_makes_an_entry() {
    let c = PageClock::default();
    assert!(c.existing("S1").is_none());
    assert!(c.sessions().is_empty());
}

/// Two overlapping advances whose calls reach the page clock in the other order end at the later instant.
#[test]
fn the_instant_never_moves_back() {
    let c = PageClock::default();
    c.set(START_UNIX_MS + 10);
    c.set(START_UNIX_MS + 5);
    assert_eq!(c.ms(), START_UNIX_MS + 10);
    c.set(START_UNIX_MS + 11);
    assert_eq!(c.ms(), START_UNIX_MS + 11);
}

#[tokio::test]
async fn a_later_advance_that_finishes_first_is_not_undone_by_an_earlier_one() {
    let (cdp, peer) = counting_peer();
    let layers = Layers::new();
    sync_target(&cdp, &layers, "S1").await.unwrap();
    follow(&cdp, &layers, START_UNIX_MS + 10).await.unwrap();
    follow(&cdp, &layers, START_UNIX_MS + 5).await.unwrap();
    assert_eq!(layers.page_clock().ms(), START_UNIX_MS + 10);
    let adds = peer.commands_of("Page.addScriptToEvaluateOnNewDocument");
    assert_eq!(adds.len(), 2, "the earlier instant sent nothing");
    assert_eq!(
        adds[1]["params"]["source"],
        clock_source(START_UNIX_MS + 10)
    );
    peer.finish(&cdp);
}

/// A failed removal keeps the identifier of the new script, and the old one is retried (not leaked) by the
/// next sync.
#[tokio::test]
async fn a_failed_removal_loses_no_identifier_and_is_retried() {
    let removes = std::sync::atomic::AtomicUsize::new(0);
    let adds = std::sync::atomic::AtomicUsize::new(0);
    let (cdp, peer) = scripted_peer(move |cmd| {
        if cmd["method"] == "Page.addScriptToEvaluateOnNewDocument" {
            let i = adds.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return vec![ok(cmd, &json!({"identifier": format!("s{i}")}))];
        }
        if cmd["method"] == "Page.removeScriptToEvaluateOnNewDocument"
            && removes.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0
        {
            return vec![err_reply(cmd, -32000, "cannot remove")];
        }
        vec![ok(cmd, &json!({}))]
    });
    let layers = Layers::new();
    sync_target(&cdp, &layers, "S1").await.unwrap();
    let e = follow(&cdp, &layers, START_UNIX_MS + 1).await.unwrap_err();
    assert!(e.to_string().contains("cannot remove"), "{e}");
    // The next advance removes s0 again (retry) and then s1 (replaced by s2).
    follow(&cdp, &layers, START_UNIX_MS + 2).await.unwrap();
    let gone: Vec<Value> = peer
        .commands_of("Page.removeScriptToEvaluateOnNewDocument")
        .into_iter()
        .map(|c| c["params"]["identifier"].clone())
        .collect();
    assert_eq!(gone, ["s0", "s0", "s1"], "{gone:?}");
    // Nothing is left to retry: an unchanged instant sends nothing.
    let before = peer.commands().len();
    follow(&cdp, &layers, START_UNIX_MS + 2).await.unwrap();
    assert_eq!(peer.commands().len(), before);
    peer.finish(&cdp);
}

/// `follow` never makes an entry for a session that is not followed (the adversary's M1): a session
/// forgotten while another is synced stays forgotten and the next advance is clean.
#[tokio::test]
async fn follow_skips_a_session_that_was_forgotten_and_does_not_bring_it_back() {
    let (cdp, peer) = counting_peer();
    let layers = Layers::new();
    sync_target(&cdp, &layers, "S1").await.unwrap();
    layers.page_clock().forget("S1");
    follow(&cdp, &layers, START_UNIX_MS + 1).await.unwrap();
    assert!(layers.page_clock().sessions().is_empty());
    assert_eq!(peer.commands().len(), 1, "only the first registration");
    peer.finish(&cdp);
}

/// The set-up step of a session that detached before it began is a success that sends nothing.
#[tokio::test]
async fn syncing_a_session_that_detached_first_sends_nothing() {
    let (cdp, peer) = counting_peer();
    let layers = Layers::new();
    layers.page_clock().forget("S1");
    sync_target(&cdp, &layers, "S1").await.unwrap();
    assert!(peer.commands().is_empty());
    peer.finish(&cdp);
}

// ---- registering and replacing the clock script of a target ----

use crate::testkit::{ok, scripted_peer};

fn err_reply(cmd: &Value, code: i64, message: &str) -> Value {
    json!({"id": cmd["id"], "error": {"code": code, "message": message}})
}

/// A peer that answers `Page.addScriptToEvaluateOnNewDocument` with `s<n>` (n counting up) and everything
/// else with `{}`.
fn counting_peer() -> (Cdp, crate::testkit::Peer) {
    let n = std::sync::atomic::AtomicUsize::new(0);
    scripted_peer(move |cmd| {
        if cmd["method"] == "Page.addScriptToEvaluateOnNewDocument" {
            let i = n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            vec![ok(cmd, &json!({"identifier": format!("s{i}")}))]
        } else {
            vec![ok(cmd, &json!({}))]
        }
    })
}

fn methods(peer: &crate::testkit::Peer) -> Vec<(String, Value)> {
    peer.commands()
        .iter()
        .map(|c| {
            (
                c["method"].as_str().unwrap().to_owned(),
                c["params"].clone(),
            )
        })
        .collect()
}

#[tokio::test]
async fn the_first_sync_registers_the_script_at_the_current_instant_and_runs_it_at_once() {
    let (cdp, peer) = counting_peer();
    let layers = Layers::new();
    sync_target(&cdp, &layers, "S1").await.unwrap();
    let sent = methods(&peer);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].0, "Page.addScriptToEvaluateOnNewDocument");
    assert_eq!(sent[0].1["source"], clock_source(START_UNIX_MS));
    assert_eq!(sent[0].1["runImmediately"], true);
    peer.finish(&cdp);
}

#[tokio::test]
async fn advancing_registers_the_new_script_and_then_removes_the_old_one() {
    let (cdp, peer) = counting_peer();
    let layers = Layers::new();
    sync_target(&cdp, &layers, "S1").await.unwrap();
    follow(&cdp, &layers, START_UNIX_MS + 1000).await.unwrap();
    let sent = methods(&peer);
    let kinds: Vec<&str> = sent.iter().map(|(m, _)| m.as_str()).collect();
    assert_eq!(
        kinds,
        [
            "Page.addScriptToEvaluateOnNewDocument",
            "Page.addScriptToEvaluateOnNewDocument",
            "Page.removeScriptToEvaluateOnNewDocument"
        ],
        "add first, so a navigation between the two calls still runs one of them"
    );
    assert_eq!(sent[1].1["source"], clock_source(START_UNIX_MS + 1000));
    assert_eq!(sent[1].1["runImmediately"], true);
    assert_eq!(sent[2].1, json!({"identifier": "s0"}), "the OLD identifier");
    // A third instant removes the second registration, not the first again.
    follow(&cdp, &layers, START_UNIX_MS + 2000).await.unwrap();
    let sent = methods(&peer);
    assert_eq!(sent.last().unwrap().1, json!({"identifier": "s1"}));
    peer.finish(&cdp);
}

#[tokio::test]
async fn an_unchanged_instant_sends_nothing() {
    let (cdp, peer) = counting_peer();
    let layers = Layers::new();
    sync_target(&cdp, &layers, "S1").await.unwrap();
    follow(&cdp, &layers, START_UNIX_MS).await.unwrap();
    sync_target(&cdp, &layers, "S1").await.unwrap();
    assert_eq!(methods(&peer).len(), 1);
    peer.finish(&cdp);
}

#[tokio::test]
async fn every_registered_target_follows_and_a_forgotten_one_does_not() {
    let (cdp, peer) = counting_peer();
    let layers = Layers::new();
    sync_target(&cdp, &layers, "S1").await.unwrap();
    sync_target(&cdp, &layers, "S2").await.unwrap();
    layers.page_clock().forget("S1");
    follow(&cdp, &layers, START_UNIX_MS + 5).await.unwrap();
    let on = |session: &str| {
        peer.commands()
            .iter()
            .filter(|c| c["sessionId"] == session)
            .count()
    };
    assert_eq!(on("S1"), 1, "S1 detached: nothing after");
    assert_eq!(on("S2"), 3, "S2: register, replace, remove");
    peer.finish(&cdp);
}

/// A failed registration leaves the old one in place (it is removed only after the new one exists) and is
/// the error of the call.
#[tokio::test]
async fn a_failed_add_is_an_error_and_the_old_script_stays() {
    let adds = std::sync::atomic::AtomicUsize::new(0);
    let (cdp, peer) = scripted_peer(move |cmd| {
        if cmd["method"] == "Page.addScriptToEvaluateOnNewDocument" {
            if adds.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                vec![ok(cmd, &json!({"identifier": "first"}))]
            } else {
                vec![err_reply(cmd, -32000, "no")]
            }
        } else {
            vec![ok(cmd, &json!({}))]
        }
    });
    let layers = Layers::new();
    sync_target(&cdp, &layers, "S1").await.unwrap();
    let e = follow(&cdp, &layers, START_UNIX_MS + 1).await.unwrap_err();
    assert!(e.to_string().contains("no"), "{e}");
    assert!(
        peer.commands_of("Page.removeScriptToEvaluateOnNewDocument")
            .is_empty()
    );
    peer.finish(&cdp);
}

#[tokio::test]
async fn an_add_without_an_identifier_is_a_protocol_error() {
    let (cdp, peer) = scripted_peer(|cmd| vec![ok(cmd, &json!({}))]);
    let e = sync_target(&cdp, &Layers::new(), "S1").await.unwrap_err();
    assert!(matches!(e, Error::Protocol(_)), "{e}");
    peer.finish(&cdp);
}

/// A target that detached while the advance ran is not an error; one that is still registered is.
#[tokio::test]
async fn a_failure_on_a_target_that_detached_is_not_an_error_and_on_one_that_did_not_it_is() {
    for detached in [true, false] {
        let layers = Layers::new();
        let l = layers.clone();
        let adds = std::sync::atomic::AtomicUsize::new(0);
        let (cdp, peer) = scripted_peer(move |cmd| {
            if cmd["method"] == "Page.addScriptToEvaluateOnNewDocument" {
                if adds.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    return vec![ok(cmd, &json!({"identifier": "first"}))];
                }
                if detached {
                    l.page_clock().forget("S1");
                }
                return vec![err_reply(cmd, -32001, "session gone")];
            }
            vec![ok(cmd, &json!({}))]
        });
        sync_target(&cdp, &layers, "S1").await.unwrap();
        let result = follow(&cdp, &layers, START_UNIX_MS + 1).await;
        assert_eq!(result.is_ok(), detached, "{result:?}");
        peer.finish(&cdp);
    }
}

/// An advance that lands while a registration is in flight is not lost: the sync repeats until the
/// instant it applied is the current one.
#[tokio::test]
async fn an_instant_that_changes_during_a_registration_is_applied_too() {
    let layers = Layers::new();
    let l = layers.clone();
    let adds = std::sync::atomic::AtomicUsize::new(0);
    let (cdp, peer) = scripted_peer(move |cmd| {
        if cmd["method"] == "Page.addScriptToEvaluateOnNewDocument" {
            let i = adds.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if i == 0 {
                l.page_clock().set(START_UNIX_MS + 77);
            }
            return vec![ok(cmd, &json!({"identifier": format!("s{i}")}))];
        }
        vec![ok(cmd, &json!({}))]
    });
    sync_target(&cdp, &layers, "S1").await.unwrap();
    let adds = peer.commands_of("Page.addScriptToEvaluateOnNewDocument");
    assert_eq!(adds.len(), 2);
    assert_eq!(
        adds[1]["params"]["source"],
        clock_source(START_UNIX_MS + 77)
    );
    assert_eq!(
        peer.commands_of("Page.removeScriptToEvaluateOnNewDocument")[0]["params"],
        json!({"identifier": "s0"})
    );
    peer.finish(&cdp);
}

#[path = "clock_adv471_r1_tests.rs"]
mod adv471_r1;

/// A target that is forgotten **while its sync waits for the entry's lock** sends nothing when the lock is
/// released (the re-check after the lock).
#[tokio::test]
async fn a_target_forgotten_while_its_sync_waits_for_the_lock_sends_nothing() {
    let (cdp, peer) = counting_peer();
    let layers = Layers::new();
    sync_target(&cdp, &layers, "S1").await.unwrap();
    let entry = layers.page_clock().existing("S1").unwrap();
    let held = entry.lock().await;
    let (c, l) = (cdp.clone(), layers.clone());
    let task = tokio::spawn(async move { follow(&c, &l, START_UNIX_MS + 1).await });
    // The follow is parked on the lock once it has nothing else to do: give it the thread, then detach.
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    layers.page_clock().forget("S1");
    drop(held);
    task.await.unwrap().unwrap();
    assert_eq!(peer.commands().len(), 1, "only the first registration");
    peer.finish(&cdp);
}
