//! Unit tests of `session`.

use super::*;
use std::sync::Arc;

use crate::testkit::{done, fake_peer, ok};

#[tokio::test]
async fn an_exception_in_the_page_is_reported_with_its_text_escaped() {
    let (cdp, peer) = fake_peer(|cmd| {
        vec![ok(
            cmd,
            &json!({"exceptionDetails": {"text": "boom\u{1b}[2K\u{7f}\u{85}\u{202e}end\r"}}),
        )]
    });
    let session = Session::new(cdp.clone(), "S".to_owned());
    let err = session.evaluate("throw 1").await.unwrap_err();
    done(&cdp, peer);
    let msg = err.to_string();
    assert!(matches!(err, Error::Protocol(_)), "{msg:?}");
    assert!(msg.contains("threw"), "{msg:?}");
    assert!(
        !msg.chars().any(char::is_control) && !msg.contains('\u{202e}'),
        "peer text reached the message raw: {msg:?}"
    );
    // serde_json's Display writes DEL and C1 raw; our escape is what removes them.
    assert!(
        msg.contains("\\u{7f}") && msg.contains("\\u{85}"),
        "{msg:?}"
    );
}

#[tokio::test]
async fn a_value_is_returned_by_value_and_an_absent_one_is_null() {
    let (cdp, peer) = fake_peer(|cmd| {
        if cmd["params"]["expression"] == "1" {
            vec![ok(cmd, &json!({"result": {"value": 42}}))]
        } else {
            vec![ok(cmd, &json!({"result": {"type": "undefined"}}))]
        }
    });
    let session = Session::new(cdp.clone(), "S".to_owned());
    assert_eq!(session.evaluate("1").await.unwrap(), json!(42));
    assert_eq!(session.evaluate("undefined").await.unwrap(), Value::Null);
    done(&cdp, peer);
}

/// When the harness killed Chrome on purpose (a refused target could not be held inert) the page's own
/// commands are not transport errors: the verdict is the end-of-test check's. Without that a test that
/// navigates while a refused worker is announced fails with a bare `Closed` instead of its violations.
#[tokio::test]
async fn commands_after_a_deliberate_kill_answer_null_and_after_any_other_loss_fail() {
    for (uninert, deliberate) in [(true, true), (false, false)] {
        let (cdp, peer) = fake_peer(|cmd| vec![ok(cmd, &json!({}))]);
        let layers = crate::layers::Layers::new();
        if uninert {
            layers.note_uninert("worker W1");
        }
        cdp.shutdown();
        let page = Session::for_page(cdp.clone(), "S".to_owned(), layers);
        let sent = page.send("Runtime.evaluate", json!({})).await;
        let evaluated = page.evaluate("1").await;
        let navigated = page.navigate("about:blank").await;
        if deliberate {
            assert_eq!(sent.unwrap(), Value::Null);
            assert_eq!(evaluated.unwrap(), Value::Null);
            navigated.unwrap();
        } else {
            assert!(matches!(sent, Err(Error::Closed(_))));
            assert!(matches!(evaluated, Err(Error::Closed(_))));
            assert!(matches!(navigated, Err(Error::Closed(_))));
        }
        done(&cdp, peer);
    }
    // A session that is not the adopted page's has no layers and never swallows an error.
    let (cdp, peer) = fake_peer(|cmd| vec![ok(cmd, &json!({}))]);
    cdp.shutdown();
    let plain = Session::new(cdp.clone(), "S".to_owned());
    assert!(matches!(
        plain.send("X", json!({})).await,
        Err(Error::Closed(_))
    ));
    done(&cdp, peer);
}

/// The kill happens **while the command is in flight** (a refused worker is announced by the page's own script
/// and the harness kills Chrome before the answer): whether it was on purpose is asked when the answer comes,
/// not when the command is sent (`adversary_470_r4`).
#[tokio::test]
async fn a_kill_that_happens_while_a_command_is_in_flight_still_counts_as_on_purpose() {
    for plain in [true, false] {
        let layers = crate::layers::Layers::new();
        let slot: std::sync::Arc<std::sync::Mutex<Option<crate::cdp::Cdp>>> = Arc::default();
        let (l, s) = (layers.clone(), slot.clone());
        let (cdp, peer) = fake_peer(move |_cmd| {
            if !plain {
                l.note_uninert("worker W1");
            }
            if let Some(cdp) = s.lock().unwrap().as_ref() {
                cdp.shutdown();
            }
            Vec::new()
        });
        *slot.lock().unwrap() = Some(cdp.clone());
        let page = Session::for_page(cdp.clone(), "S".to_owned(), layers);
        let sent = page.send("Runtime.evaluate", json!({})).await;
        let within = page
            .send_within(
                "Runtime.evaluate",
                json!({}),
                std::time::Duration::from_secs(30),
            )
            .await;
        for r in [&sent, &within] {
            assert_eq!(r.is_ok(), !plain, "on purpose {}: {r:?}", !plain);
        }
        done(&cdp, peer);
    }
}
