//! Unit tests of `session`.

use super::*;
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

#[tokio::test]
async fn a_session_and_its_clones_share_the_navigated_flag() {
    let (cdp, peer) = fake_peer(|cmd| {
        let mut out = vec![ok(cmd, &json!({}))];
        out.push(json!({"method": "Page.loadEventFired", "sessionId": "S", "params": {}}));
        out
    });
    let session = Session::new(cdp.clone(), "S".to_owned());
    let clone = session.clone();
    assert!(!session.has_navigated() && !clone.has_navigated());
    session.navigate("about:blank").await.unwrap();
    assert!(session.has_navigated() && clone.has_navigated());
    done(&cdp, peer);
}
