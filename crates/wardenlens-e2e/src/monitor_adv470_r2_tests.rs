//! Adversary round 2 of #470: the first document of an allowed, paused target, and the escaping of the
//! format characters the round-2 list still misses.

use super::*;
use crate::testkit::{ok, scripted_peer};

/// ADR 0011 section 3 item 7 (c): the layers are on **before** the target runs. An allowed `iframe` target
/// (an out-of-process frame, a sandboxed `srcdoc` frame for one) is attached paused **with its first
/// document already created**: a script registered with `Page.addScriptToEvaluateOnNewDocument` and no
/// `runImmediately` only reaches documents created later, so the frame's first document would run with no
/// reporter and no WebRTC wrapper (measured in `tests/adversary_470_r2.rs`: a datagram reached the
/// `127.0.0.2` stand-in and the test passed). Refused targets already pass `runImmediately: true` (M32).
#[tokio::test]
async fn adv470r2_the_scripts_of_a_paused_allowed_target_run_in_its_first_document() {
    let (cdp, mut peer) = scripted_peer(|cmd| vec![ok(cmd, &json!({"identifier": "s"}))]);
    let layers = Layers::new();
    layers.allow_origin_port(41234);
    let _ready = install(&cdp, &layers, "P");
    peer.push(&json!({"method": "Target.attachedToTarget", "params": {
        "targetInfo": {"targetId": "F1", "type": "iframe", "url": "about:srcdoc"},
        "waitingForDebugger": true, "sessionId": "SF",
    }}));
    peer.expect("Runtime.runIfWaitingForDebugger", 1).await;
    let scripts: Vec<Value> = peer
        .commands_of("Page.addScriptToEvaluateOnNewDocument")
        .into_iter()
        .filter(|c| c["sessionId"] == "SF")
        .collect();
    // The reporter, the WebRTC wrapper, the random shim (#471) and the clock (#471): every one runs at once.
    assert_eq!(scripts.len(), 4, "{scripts:?}");
    for s in &scripts {
        assert_eq!(
            s["params"]["runImmediately"], true,
            "a script of the paused iframe target does not run in its first document: runImmediately = {}",
            s["params"]["runImmediately"]
        );
    }
    peer.finish(&cdp);
}

/// The doc of `escape_controls` (round 2): "Every character Unicode marks `Default_Ignorable_Code_Point`
/// or category `Cf`". These are `Cf` and are not in the list: the Arabic number signs and end of ayah, the
/// Syriac abbreviation mark, the Arabic pound/piastre marks above and the disputed end of ayah, the Kaithi
/// number signs, and the Egyptian hieroglyph format controls.
#[test]
fn adv470r2_every_cf_character_is_escaped() {
    for c in [
        '\u{0600}',
        '\u{0605}',
        '\u{06DD}',
        '\u{070F}',
        '\u{0890}',
        '\u{0891}',
        '\u{08E2}',
        '\u{110BD}',
        '\u{110CD}',
        '\u{13430}',
        '\u{1343F}',
    ] {
        let shown = Violation::WindowOpen {
            url: peer_text(&format!("ok{c}x")),
        }
        .to_string();
        assert!(
            !shown.contains(c),
            "U+{:04X} (Cf) reached the failure message raw: {shown:?}",
            u32::from(c)
        );
    }
}
