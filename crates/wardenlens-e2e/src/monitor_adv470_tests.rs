//! Adversary round 1 of #470: refused targets whose layers cannot be enabled, and the escaping of peer
//! text in entries.

use super::*;
use crate::testkit::{ok, scripted_peer};

const GUARD: Duration = Duration::from_secs(30);

fn attached(session: &str, target: &str, kind: &str) -> Value {
    json!({"method": "Target.attachedToTarget", "params": {
        "targetInfo": {"targetId": target, "type": kind, "url": "about:blank"},
        "waitingForDebugger": true, "sessionId": session,
    }})
}

/// ADR 0011 section 3 item 7 (d): "A target with no session in its event, **or one whose layers cannot be
/// enabled, can only be closed.**" A refused target whose `Fetch.enable` (or binding, or wrapper) fails must
/// therefore not be resumed: resumed, it runs with nothing failing its requests (a worker or service worker
/// with no `Fetch`), or with no WebRTC wrapper in the first document the opener can reach (M32).
#[tokio::test]
async fn adv470_a_refused_target_whose_layers_cannot_be_enabled_is_closed_not_resumed() {
    for (kind, failing) in [
        ("service_worker", "Fetch.enable"),
        ("page", "Fetch.enable"),
        ("page", "Runtime.addBinding"),
        ("page", "Page.addScriptToEvaluateOnNewDocument"),
    ] {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let failing_owned = failing.to_owned();
        let (cdp, peer) = scripted_peer(move |cmd| {
            let method = cmd["method"].as_str().unwrap_or("").to_owned();
            let on_refused = cmd["sessionId"] == "SX";
            // The close comes from the browser connection: wake the waiter for it as well, so that a close
            // ends the wait at once instead of at the hang guard.
            if on_refused || method == "Target.closeTarget" {
                let _sent = tx.send(method.clone());
            }
            if on_refused && method == failing_owned {
                vec![
                    json!({"id": cmd["id"], "error": {"code": -32601, "message": "not available here"}}),
                ]
            } else {
                vec![ok(cmd, &json!({}))]
            }
        });
        let layers = Layers::new();
        layers.allow_origin_port(41234);
        let _ready = install(&cdp, &layers, "P");
        peer.push(&attached("SX", "T2", kind));
        // The refusal ends either in a resume on the target's session or in a close from the browser
        // connection; wait for whichever comes (the hang guard only bounds a hang).
        let outcome = tokio::time::timeout(GUARD, async {
            loop {
                if !peer.commands_of("Target.closeTarget").is_empty() {
                    return "closed";
                }
                match rx.recv().await {
                    Some(m) if m == "Runtime.runIfWaitingForDebugger" => return "resumed",
                    Some(_) => {}
                    None => return "gone",
                }
            }
        })
        .await;
        let outcome = match outcome {
            Ok(o) => o,
            // Neither resumed nor (yet) closed: look once more for the close.
            Err(_) if !peer.commands_of("Target.closeTarget").is_empty() => "closed",
            Err(_) => "neither",
        };
        assert_eq!(
            outcome, "closed",
            "a refused {kind} target whose {failing} failed was {outcome}, not closed (ADR 0011 3.7 (d))"
        );
        peer.finish(&cdp);
    }
}

/// #480 item 2 / the doc of `escape_controls`: "every invisible format character that can reorder or hide
/// text ... is replaced by its Rust escape". The Unicode TAG characters (U+E0000..U+E007F, category Cf) are
/// invisible in a terminal and spell hidden ASCII ("ASCII smuggling"); U+180E and the other Cf characters
/// below are invisible too. A popup URL or a page report carrying them must not reach the message raw.
#[test]
fn adv470_invisible_format_characters_outside_the_listed_ranges_are_escaped_too() {
    for c in [
        '\u{180E}',  // Mongolian vowel separator (Cf)
        '\u{E0001}', // language tag (Cf)
        '\u{E0041}', // TAG LATIN CAPITAL LETTER A (Cf): invisible "A"
        '\u{E007F}', // cancel tag (Cf)
        '\u{1BCA0}', // shorthand format letter overlap (Cf)
        '\u{1D173}', // musical symbol begin beam (Cf)
    ] {
        let text = format!("ok{c}hidden");
        let v = Violation::WindowOpen {
            url: peer_text(&text),
        };
        let shown = v.to_string();
        assert!(
            !shown.contains(c),
            "U+{:04X} reached the failure message raw: {shown:?}",
            u32::from(c)
        );
    }
}
