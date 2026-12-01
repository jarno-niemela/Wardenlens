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

#[test]
fn every_topic_row_maps_or_is_counted() {
    paused(async {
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
    });
}

#[test]
fn invalid_and_surplus_notifications_are_counted_and_valid_ones_still_arrive() {
    paused(async {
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
    });
}

// ---- a topic is a QName: matched by namespace, not by prefix ----

const TOPICS_NS: &str = "http://www.onvif.org/ver10/topics";

/// A motion notification whose topic text is `topic`, with `on_topic` and `on_notification` as
/// extra attributes of the `Topic` and of the `NotificationMessage` element.
fn qname_note(topic: &str, on_topic: &str, on_notification: &str) -> String {
    format!(
        "<wsnt:NotificationMessage{on_notification}><wsnt:Topic Dialect=\"http://www.onvif.org/ver10/tev/topicExpression/ConcreteSet\"{on_topic}>{topic}</wsnt:Topic>\
         <wsnt:Message><tt:Message PropertyOperation=\"Changed\"><tt:Data><tt:SimpleItem Name=\"IsMotion\" Value=\"true\"/></tt:Data></tt:Message></wsnt:Message></wsnt:NotificationMessage>"
    )
}

#[test]
#[expect(clippy::too_many_lines, reason = "one row per QName rule (TEST-9)")]
fn topics_are_matched_by_namespace_not_by_prefix() {
    paused(async {
        const M: &str = "RuleEngine/CellMotionDetector/Motion";
        let many: String = (0..16)
            .map(|i| format!(" xmlns:p{i}=\"urn:example:{i}\""))
            .chain([format!(" xmlns:tns1=\"{TOPICS_NS}\"")])
            .collect();
        let foreign = r#" xmlns:tns1="urn:example:not-onvif""#;
        let rows: Vec<(&str, String, String, String, bool)> = vec![
            (
                "the usual prefix, bound at the root",
                format!("tns1:{M}"),
                String::new(),
                String::new(),
                true,
            ),
            (
                "another prefix for the ONVIF namespace",
                format!("tnsx:{M}"),
                format!(" xmlns:tnsx=\"{TOPICS_NS}\""),
                String::new(),
                true,
            ),
            (
                "the same, bound on an ancestor",
                format!("tnsx:{M}"),
                String::new(),
                format!(" xmlns:tnsx=\"{TOPICS_NS}\""),
                true,
            ),
            (
                "the default namespace",
                M.to_owned(),
                format!(" xmlns=\"{TOPICS_NS}\""),
                String::new(),
                true,
            ),
            (
                "tns1 rebound to a foreign namespace on the topic",
                format!("tns1:{M}"),
                foreign.to_owned(),
                String::new(),
                false,
            ),
            (
                "tns1 rebound on an ancestor, nearer than the root",
                format!("tns1:{M}"),
                String::new(),
                foreign.to_owned(),
                false,
            ),
            (
                "an undeclared prefix",
                format!("zz:{M}"),
                String::new(),
                String::new(),
                false,
            ),
            (
                "no prefix and no default namespace",
                M.to_owned(),
                String::new(),
                String::new(),
                false,
            ),
            (
                "the ONVIF URI with a trailing slash",
                format!("tnsx:{M}"),
                format!(" xmlns:tnsx=\"{TOPICS_NS}/\""),
                String::new(),
                false,
            ),
            (
                "the ONVIF URI in other case",
                format!("tnsx:{M}"),
                format!(" xmlns:tnsx=\"{}\"", TOPICS_NS.to_uppercase()),
                String::new(),
                false,
            ),
            (
                "an over-long URI shadows the root binding",
                format!("tns1:{M}"),
                format!(" xmlns:tns1=\"urn:{}\"", "a".repeat(300)),
                String::new(),
                false,
            ),
            (
                // Ruled change (round 3): this row asserted that an element with more than 16
                // declarations resolves nothing, which dropped every real Tapo event (27
                // declarations on the Envelope). Any number up to the document limit resolves.
                "17 declarations on the topic element, tns1 the last: it resolves",
                format!("tns1:{M}"),
                many,
                String::new(),
                true,
            ),
        ];
        for (name, topic, on_topic, on_note, mapped) in rows {
            let mut r = rig().await;
            // A marker signal after the row, so the row's own outcome is known.
            r.queue(
                vec![create_good()],
                vec![pull(&[
                    qname_note(&topic, &on_topic, &on_note),
                    note(MOTION, Some("Changed"), "IsMotion", "false"),
                ])],
                vec![],
            );
            assert!(
                matches!(r.item().await, SourceItem::Connected { .. }),
                "{name}"
            );
            let want = if mapped {
                SignalState::Active
            } else {
                SignalState::Inactive
            };
            match r.item().await {
                SourceItem::Signal(s) => {
                    assert_eq!((s.kind, s.state), (EventKind::Motion, want), "{name}");
                }
                other => panic!("{name}: {other:?}"),
            }
            assert_eq!(
                r.src.counters().unknown_topics,
                u64::from(!mapped),
                "{name}"
            );
        }
    });
}
