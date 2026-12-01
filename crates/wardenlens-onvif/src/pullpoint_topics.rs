//! The ONVIF topic to `EventKind` mapping (ADR 0002 section 4, ADR 0007 section 7). Pure.
//!
//! A topic is a `QName`: the prefix (`tns1` by convention) is the camera's choice, so the topic is
//! matched by **namespace**. The prefix must resolve, through the `xmlns` declarations in scope at
//! the topic element, to `http://www.onvif.org/ver10/topics`; any other namespace, or a prefix
//! that is not declared, is an unknown topic. In the table `tns1:` stands for that binding.
//!
//! | topic | `Data` item | kind |
//! |---|---|---|
//! | `tns1:RuleEngine/CellMotionDetector/Motion` | `IsMotion` | `motion` (observed) |
//! | `tns1:RuleEngine/PeopleDetector/People` | `IsPeople` | `person` (observed true and false) |
//! | `tns1:RuleEngine/<any>/Intrusion` | `IsIntrusion` | `intrusion` (advertised, never triggered) |
//! | `tns1:RuleEngine/<any>/LineCross` | `IsLineCross` | `line_cross` (likewise) |
//! | `tns1:RuleEngine/<any>/Tamper` | `IsTamper` | `tamper` (likewise) |
//! | `tns1:RuleEngine/<any>/TPSmartEvent` | `IsTPSmartEvent` | `smart_event` (likewise) |
//!
//! The item value `true` or `1` is `Active`, `false` or `0` is `Inactive` (an `xs:boolean`);
//! `PropertyOperation` `Initialized`, `Changed` or absent are alike. `Deleted` is ignored. Any
//! other topic is unknown. The camera's text never goes further than this table: the kind is a
//! closed enum (SEC-2).

use wardenlens_core::events::{EventKind, SignalState};

use crate::pullpoint::{Notification, PropertyOperation};

const RULE_ENGINE: &str = "RuleEngine/";
/// The namespace of the ONVIF topic set.
const TOPICS_NAMESPACE: &str = "http://www.onvif.org/ver10/topics";

/// What one notification is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mapped {
    /// An activity message.
    Signal(EventKind, SignalState),
    /// A topic that is not in the table.
    Unknown,
    /// A known topic that says nothing about activity (`Deleted`).
    Ignored,
    /// A known topic whose item is missing or is not a boolean.
    Invalid,
}

/// The kind and the `Data` item name of a topic, or `None` for an unknown topic.
fn row(n: &Notification) -> Option<(EventKind, &'static str)> {
    if n.topic_namespace.as_deref() != Some(TOPICS_NAMESPACE) {
        return None;
    }
    let local = n.topic.split_once(':').map_or(n.topic.as_str(), |(_, l)| l);
    let rest = local.strip_prefix(RULE_ENGINE)?;
    let (group, leaf) = rest.split_once('/')?;
    match (group, leaf) {
        ("CellMotionDetector", "Motion") => Some((EventKind::Motion, "IsMotion")),
        ("PeopleDetector", "People") => Some((EventKind::Person, "IsPeople")),
        (g, "Intrusion") if !g.is_empty() => Some((EventKind::Intrusion, "IsIntrusion")),
        (g, "LineCross") if !g.is_empty() => Some((EventKind::LineCross, "IsLineCross")),
        (g, "Tamper") if !g.is_empty() => Some((EventKind::Tamper, "IsTamper")),
        (g, "TPSmartEvent") if !g.is_empty() => Some((EventKind::SmartEvent, "IsTPSmartEvent")),
        _ => None,
    }
}

/// Maps one parsed notification.
pub(crate) fn map(n: &Notification) -> Mapped {
    let Some((kind, item)) = row(n) else {
        return Mapped::Unknown;
    };
    if n.property_operation == Some(PropertyOperation::Deleted) {
        return Mapped::Ignored;
    }
    match n.data(item) {
        Some("true" | "1") => Mapped::Signal(kind, SignalState::Active),
        Some("false" | "0") => Mapped::Signal(kind, SignalState::Inactive),
        _ => Mapped::Invalid,
    }
}
