//! The report: one JSON document, and the same as text. It holds counts, times and the names of the list; no path.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::reader::Hole;

/// Counts by a fixed name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Tally(BTreeMap<&'static str, u64>);

impl Tally {
    pub(super) fn count(&mut self, name: &'static str) {
        self.add(name, 1);
    }

    fn add(&mut self, name: &'static str, times: u64) {
        let count = self.0.entry(name).or_default();
        *count = count.saturating_add(times);
    }

    pub(super) fn sum(&self) -> u64 {
        self.0
            .values()
            .fold(0, |sum, count| sum.saturating_add(*count))
    }

    pub(super) fn json(&self) -> Value {
        json!(self.0)
    }
}

/// Rounded to three digits; `None` of nothing.
#[expect(
    clippy::as_conversions,
    clippy::cast_precision_loss,
    reason = "counts far below 2^52, for people to read"
)]
pub(super) fn share(part: u64, of: u64) -> Option<f64> {
    (of > 0).then(|| (part as f64 / of as f64 * 1000.0).round() / 1000.0)
}

/// Video that was not played, by cause.
pub(super) fn holes(holes: &[Hole]) -> Value {
    let (mut counts, mut lengths) = (Tally::default(), Tally::default());
    for hole in holes {
        let why = hole.why.as_str();
        counts.count(why);
        lengths.add(why, u64::try_from(hole.ms()).unwrap_or(0));
    }
    let seconds = lengths.0.iter().map(|(why, ms)| (*why, ms / 1000));
    json!({"count": counts.json(), "seconds": seconds.collect::<BTreeMap<_, _>>()})
}

/// The same document for people: one line per value, one per element of a list.
pub(super) fn text(value: &Value) -> String {
    fn lines(value: &Value, depth: usize, out: &mut String) {
        let Value::Object(fields) = value else {
            return;
        };
        for (name, value) in fields {
            let (name, indent) = (name.replace('_', " "), "  ".repeat(depth));
            let deeper = depth.saturating_add(1);
            match value {
                Value::Object(fields) if fields.values().any(|v| v.is_object() || v.is_array()) => {
                    out.extend([indent.as_str(), name.as_str(), ":\n"]);
                    lines(value, deeper, out);
                }
                Value::Array(list) if list.iter().any(Value::is_object) => {
                    for one in list {
                        out.extend([indent.as_str(), name.as_str(), ":\n"]);
                        lines(one, deeper, out);
                    }
                }
                _ => out.extend([
                    indent.as_str(),
                    name.as_str(),
                    ": ",
                    &inline(value),
                    "
",
                ]),
            }
        }
    }
    let mut out = String::new();
    lines(value, 0, &mut out);
    out
}

fn inline(value: &Value) -> String {
    match value {
        Value::Null => "-".to_owned(),
        Value::String(text) => text.clone(),
        Value::Object(fields) => {
            let fields = fields.iter();
            let fields = fields.map(|(name, value)| format!("{name} {}", inline(value)));
            let all = fields.collect::<Vec<_>>().join(", ");
            if all.is_empty() {
                "none".to_owned()
            } else {
                all
            }
        }
        other => other.to_string(),
    }
}
