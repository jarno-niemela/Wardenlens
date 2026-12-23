//! Adversary finding of #318: the nonce count goes up for an answer that was never sent.

use std::time::Duration;

use wardenlens_core::events::{SignalSource as _, SourceItem};

use crate::rig::{Camera, NONCE, OK, Policy, challenge, paused, rig, unauthorized};

/// `nc` is the number of requests sent with the nonce (RFC 7616 3.4). An answer that never left,
/// because the second connection could not be opened, is not one of them.
#[test]
fn an_answer_that_was_never_sent_does_not_use_up_a_nonce_count() {
    paused(async {
        let mut r = rig();
        let net = r.net.clone();
        let (src, cameras) = r.parts();
        let (item, count) = tokio::join!(src.next(), async {
            let mut first = Camera::new(cameras.recv().await.expect("a connection"));
            first.read_plain().await;
            *net.policy.lock().unwrap() = Policy::Unreachable;
            let closing = unauthorized(&[&challenge(NONCE)])
                .replace("Content-Length", "Connection: close\r\nContent-Length");
            first.send(&closing).await;
            first.closed().await;
            tokio::time::sleep(Duration::from_secs(1)).await;
            *net.policy.lock().unwrap() = Policy::Dial;
            let mut second = Camera::new(cameras.recv().await.expect("a retry"));
            let login = second.until_login().await;
            second.send(OK).await;
            login.param("nc").unwrap().to_owned()
        });
        assert!(matches!(item, Ok(SourceItem::Connected { .. })), "{item:?}");
        assert_eq!(count, "00000001", "the first login the camera ever saw");
    });
}
