//! `pull_messages_request_timeout`: the clamp of the timeout and of the message limit (task #314).

use crate::pullpoint::{
    MAX_NOTIFICATIONS, MAX_PULL_TIMEOUT_SECS, PullPointRequest, pull_messages_request,
    pull_messages_request_timeout,
};

fn text(r: &PullPointRequest) -> String {
    String::from_utf8(r.envelope.to_vec()).expect("utf-8")
}

#[test]
fn the_timeout_is_clamped_to_one_through_five_whole_seconds() {
    assert_eq!(MAX_PULL_TIMEOUT_SECS, 5);
    let rows = [
        (0, "PT1S"),
        (1, "PT1S"),
        (3, "PT3S"),
        (5, "PT5S"),
        (6, "PT5S"),
        (99, "PT5S"),
    ];
    for (secs, want) in rows {
        let r = pull_messages_request_timeout(None, 10, secs).expect("request");
        assert!(
            text(&r).contains(&format!("<tev:Timeout>{want}</tev:Timeout>")),
            "{secs}: {}",
            text(&r)
        );
    }
    let r = pull_messages_request_timeout(None, 10, u64::MAX).expect("request");
    assert!(text(&r).contains("<tev:Timeout>PT5S</tev:Timeout>"));
}

#[test]
fn the_plain_request_asks_for_the_full_timeout_and_the_limit_is_clamped() {
    let r = pull_messages_request(None, 10).expect("request");
    assert!(text(&r).contains("<tev:Timeout>PT5S</tev:Timeout>"));
    let max = u16::try_from(MAX_NOTIFICATIONS).expect("u16");
    for (limit, want) in [(0, 1), (1, 1), (64, max), (65, max), (u16::MAX, max)] {
        let r = pull_messages_request_timeout(None, limit, 5).expect("request");
        assert!(
            text(&r).contains(&format!("<tev:MessageLimit>{want}</tev:MessageLimit>")),
            "{limit}"
        );
    }
}
