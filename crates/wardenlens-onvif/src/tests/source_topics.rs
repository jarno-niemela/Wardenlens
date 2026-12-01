//! The `PullPoint` source: the topic mapping table and the notification counters (task #314).

use wardenlens_core::events::{EventKind, SignalState, SourceItem};

use super::source_rig::*;

// ---- the mapping table (TEST-9: one row per rule of ADR 0007 section 7) ----

#[derive(Debug, PartialEq)]
enum Want {
    Sig(EventKind, SignalState),
    Unknown,
    Invalid,
    Ignored,
}

type Row = (
    &'static str,
    Option<&'static str>,
    &'static str,
    &'static str,
    Want,
);

#[expect(
    clippy::too_many_lines,
    reason = "one row per rule of ADR 0007 section 7 (TEST-9)"
)]
fn rows() -> Vec<Row> {
    use EventKind as K;
    use SignalState::{Active, Inactive};
    vec![
        (
            MOTION,
            Some("Changed"),
            "IsMotion",
            "true",
            Want::Sig(K::Motion, Active),
        ),
        (
            MOTION,
            Some("Changed"),
            "IsMotion",
            "false",
            Want::Sig(K::Motion, Inactive),
        ),
        (
            MOTION,
            Some("Initialized"),
            "IsMotion",
            "true",
            Want::Sig(K::Motion, Active),
        ),
        (
            MOTION,
            Some("Initialized"),
            "IsMotion",
            "false",
            Want::Sig(K::Motion, Inactive),
        ),
        (
            MOTION,
            None,
            "IsMotion",
            "true",
            Want::Sig(K::Motion, Active),
        ),
        (
            MOTION,
            Some("Changed"),
            "IsMotion",
            "1",
            Want::Sig(K::Motion, Active),
        ),
        (
            MOTION,
            Some("Changed"),
            "IsMotion",
            "0",
            Want::Sig(K::Motion, Inactive),
        ),
        (
            "tns1:RuleEngine/PeopleDetector/People",
            Some("Changed"),
            "IsPeople",
            "true",
            Want::Sig(K::Person, Active),
        ),
        (
            "tns1:RuleEngine/PeopleDetector/People",
            Some("Changed"),
            "IsPeople",
            "false",
            Want::Sig(K::Person, Inactive),
        ),
        (
            "tns1:RuleEngine/MyRule/Intrusion",
            Some("Changed"),
            "IsIntrusion",
            "true",
            Want::Sig(K::Intrusion, Active),
        ),
        (
            "tns1:RuleEngine/MyRule/LineCross",
            Some("Changed"),
            "IsLineCross",
            "true",
            Want::Sig(K::LineCross, Active),
        ),
        (
            "tns1:RuleEngine/TamperDetector/Tamper",
            Some("Changed"),
            "IsTamper",
            "false",
            Want::Sig(K::Tamper, Inactive),
        ),
        (
            "tns1:RuleEngine/MyRule/TPSmartEvent",
            Some("Changed"),
            "IsTPSmartEvent",
            "true",
            Want::Sig(K::SmartEvent, Active),
        ),
        // a deleted property is not activity
        (MOTION, Some("Deleted"), "IsMotion", "true", Want::Ignored),
        // unknown topics: counted and dropped
        (
            "tns1:RuleEngine/CellMotionDetector/Other",
            Some("Changed"),
            "IsMotion",
            "true",
            Want::Unknown,
        ),
        (
            "tns1:Device/Trigger/Relay",
            Some("Changed"),
            "LogicalState",
            "true",
            Want::Unknown,
        ),
        (
            "tnsx:RuleEngine/CellMotionDetector/Motion",
            Some("Changed"),
            "IsMotion",
            "true",
            Want::Unknown,
        ),
        (
            "tns1:RuleEngine/PeopleDetector/Motion",
            Some("Changed"),
            "IsMotion",
            "true",
            Want::Unknown,
        ),
        (
            "tns1:RuleEngine/CellMotionDetector/People",
            Some("Changed"),
            "IsPeople",
            "true",
            Want::Unknown,
        ),
        (
            "tns1:RuleEngine//Tamper",
            Some("Changed"),
            "IsTamper",
            "true",
            Want::Unknown,
        ),
        (
            "tns1:RuleEngine/MyRule/Tamper/Extra",
            Some("Changed"),
            "IsTamper",
            "true",
            Want::Unknown,
        ),
        (
            "tns1:RuleEngine/Motion",
            Some("Changed"),
            "IsMotion",
            "true",
            Want::Unknown,
        ),
        // a known topic with the wrong item or a value that is no boolean
        (MOTION, Some("Changed"), "IsPeople", "true", Want::Invalid),
        (MOTION, Some("Changed"), "IsMotion", "TRUE", Want::Invalid),
        (MOTION, Some("Changed"), "IsMotion", "yes", Want::Invalid),
        (MOTION, Some("Changed"), "IsMotion", "", Want::Invalid),
    ]
}

#[tokio::test(start_paused = true)]
async fn every_topic_row_maps_or_is_counted() {
    let rows = rows();
    let mut r = rig().await;
    // Row by row, so a dropped row cannot shift the others: one response per row, then a marker.
    let mut replies = Vec::new();
    for (topic, op, item, value, _) in &rows {
        replies.push(pull(&[note(topic, *op, item, value)]));
    }
    r.queue(vec![create_good()], replies, vec![]);
    assert!(matches!(r.item().await, SourceItem::Connected { .. }));
    let (mut unknown, mut invalid, mut ignored) = (0_u64, 0_u64, 0_u64);
    let mut expected_signals = Vec::new();
    for (_, _, _, _, want) in &rows {
        match want {
            Want::Sig(k, s) => expected_signals.push((*k, *s)),
            Want::Unknown => unknown += 1,
            Want::Invalid => invalid += 1,
            Want::Ignored => ignored += 1,
        }
    }
    let mut got = Vec::new();
    for _ in &expected_signals {
        match r.item().await {
            SourceItem::Signal(s) => got.push((s.kind, s.state)),
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(got, expected_signals);
    // The last pull reply is not queued: the next item is a Lost (an over-read pull is `Close`),
    // proving every earlier row was read and nothing more was emitted for them.
    assert!(matches!(r.item().await, SourceItem::Lost { .. }));
    let c = r.src.counters();
    assert_eq!(
        (
            c.unknown_topics,
            c.invalid_notifications,
            c.ignored_notifications
        ),
        (unknown, invalid, ignored)
    );
}

#[tokio::test(start_paused = true)]
async fn invalid_and_surplus_notifications_are_counted_and_valid_ones_still_arrive() {
    let bad = "<wsnt:NotificationMessage><wsnt:Message><tt:Message/></wsnt:Message></wsnt:NotificationMessage>".to_owned();
    let mut notes = vec![bad];
    notes.extend((0..65).map(|_| motion("true")));
    let mut r = rig().await;
    r.queue(vec![create_good()], vec![pull(&notes)], vec![]);
    assert!(matches!(r.item().await, SourceItem::Connected { .. }));
    // 64 read: the invalid one and 63 valid.
    for _ in 0..63 {
        assert!(matches!(r.item().await, SourceItem::Signal(_)));
    }
    let c = r.src.counters();
    assert_eq!((c.invalid_notifications, c.truncated_notifications), (1, 2));
}
