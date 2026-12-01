//! Adversary round 3 (task #314): the renew-first rule against the 1 s renewal floor, and the
//! document-wide namespace limit against notifications that each declare their own prefixes.

use std::sync::atomic::Ordering;

use super::client::cred;
use super::server::{Reply, ok};
use super::source_rig::*;
use wardenlens_core::events::SourceItem;

/// A renew reply with both times: a grant of `secs` seconds.
fn renewed_for(secs: u32) -> Reply {
    ok(&env(&format!(
        "<wsnt:RenewResponse><wsnt:CurrentTime>2001-02-03T04:05:06Z</wsnt:CurrentTime>\
         <wsnt:TerminationTime>2001-02-03T04:05:{:02}Z</wsnt:TerminationTime></wsnt:RenewResponse>",
        6 + secs
    )))
}

/// A short grant (2 s, so the 1 s floor) with a renew round trip of 5 ms and pulls that the
/// camera holds for their whole timeout. `MIN_RENEW_AFTER` promises that a tiny grant cannot
/// make a request storm: at most one renewal per second of monotonic time, with pulls between.
fn renew_storm_case(grant: u32) {
    paused(async move {
        let mut r = rig_with(
            Some(cred()),
            |_, mono| {
                let mono = mono.clone();
                Some(Box::new(move |kind, _| {
                    if kind == "renew" {
                        mono.fetch_add(5, Ordering::SeqCst);
                    } else if kind == "pull" {
                        mono.fetch_add(1_000, Ordering::SeqCst);
                    }
                }))
            },
            |c| c,
        )
        .await;
        r.queue(
            vec![create_with_times(
                "2001-02-03T04:05:06Z",
                &format!("2001-02-03T04:05:{:02}Z", 6 + grant),
            )],
            vec![
                pull(&[motion("true")]),
                pull(&[motion("false")]),
                pull(&[motion("true")]),
            ],
            (0..20).map(|_| renewed_for(grant)).collect(),
        );
        let mut signals = 0;
        for _ in 0..6 {
            match r.next().await {
                Ok(SourceItem::Signal(_)) => signals += 1,
                Ok(SourceItem::Connected { .. }) => {}
                other => panic!("grant {grant} s: unexpected {other:?}; {:?}", r.actions()),
            }
            if signals == 3 {
                break;
            }
        }
        let q = r.q.lock().expect("queues");
        let mono_spent = r.mono.load(Ordering::SeqCst) - MONO0;
        // One renewal per second at most (MIN_RENEW_AFTER), and never two in a row with no pull.
        assert!(
            u64::try_from(q.renews_seen).expect("count") <= mono_spent / 1_000 + 1,
            "grant {grant} s: {} renewals in {mono_spent} ms of monotonic time: {:?}",
            q.renews_seen,
            r.actions()
        );
    });
}

#[test]
fn a_two_second_grant_does_not_make_a_renew_storm() {
    renew_storm_case(2);
}

#[test]
fn a_one_second_grant_does_not_make_a_renew_storm() {
    renew_storm_case(1);
}

/// One notification that declares its own prefixes on its own elements, as some servers do
/// (a WCF-style writer redeclares on every element).
fn self_declaring_motion(value: &str) -> String {
    format!(
        "<wsnt:NotificationMessage xmlns:wsnt=\"http://docs.oasis-open.org/wsn/b-2\">\
         <wsnt:Topic xmlns:tns1=\"http://www.onvif.org/ver10/topics\" Dialect=\"http://www.onvif.org/ver10/tev/topicExpression/ConcreteSet\">{MOTION}</wsnt:Topic>\
         <wsnt:Message><tt:Message xmlns:tt=\"http://www.onvif.org/ver10/schema\" UtcTime=\"2001-02-03T04:05:06Z\" PropertyOperation=\"Changed\">\
         <tt:Source xmlns:tt=\"http://www.onvif.org/ver10/schema\"><tt:SimpleItem Name=\"Rule\" Value=\"r\"/></tt:Source>\
         <tt:Data><tt:SimpleItem Name=\"IsMotion\" Value=\"{value}\"/></tt:Data></tt:Message></wsnt:Message></wsnt:NotificationMessage>"
    )
}

/// A full pull (`MessageLimit` 64, the most this crate asks for) whose notifications each carry 4
/// declarations: 6 + 64 * 4 = 262 in the reply. Every one is a valid motion signal, and the
/// reply holds no more than was asked for, so none should be lost to the namespace limit.
#[test]
fn a_full_pull_of_self_declaring_notifications_is_not_refused() {
    paused(async {
        let mut r = rig().await;
        let notes: Vec<String> = (0..64)
            .map(|i| self_declaring_motion(if i % 2 == 0 { "true" } else { "false" }))
            .collect();
        r.queue(vec![create_good()], vec![pull(&notes)], vec![]);
        let first = r.item().await;
        assert!(
            matches!(first, SourceItem::Connected { .. } | SourceItem::Signal(_)),
            "first item {first:?}"
        );
        let second = r.item().await;
        assert!(
            matches!(second, SourceItem::Signal(_)),
            "a full pull of valid notifications was refused: {second:?} {:?}",
            r.actions()
        );
    });
}
