use serde_json::{Value, json};

use super::super::event::EventTime;
use super::super::input::InputError;
use super::super::labels::{Label, Labelled, labels};
use super::START;

fn parsed(entries: &Value) -> Vec<Labelled> {
    labels(entries.to_string().as_bytes()).unwrap()
}

#[test]
fn an_entry_gives_an_event_that_closes_5_s_after_its_end() {
    let entries = json!([
        {"cam": "door", "event": 17, "start_ms": START, "end_ms": START + 2000, "label": "wind"},
        {"cam": "door", "event": "17b", "start_ms": START, "end_ms": null, "label": "cloth+streak", "note": "x"},
        {"cam": "yard", "event": 17, "start_ms": START, "label": "real"},
    ]);
    let entry = |camera: &str, id: &str, label, close| Labelled {
        camera: Some(camera.to_owned()),
        id: id.to_owned(),
        event: Ok((
            label,
            EventTime {
                start: START,
                close,
            },
        )),
    };
    let expected = [
        entry("door", "17", Label::Wind, START + 7000),
        // One that was still open has no end.
        entry("door", "17b", Label::ClothAndStreak, START + 5000),
        entry("yard", "17", Label::Real, START + 5000),
    ];
    assert_eq!(parsed(&entries), expected);
}

#[test]
fn every_label_can_be_read() {
    for name in ["real", "wind", "streak", "cloth+streak", "nothing", "light"] {
        let entries = json!([{"cam": "a", "event": 1, "start_ms": START, "label": name}]);
        let (label, _) = parsed(&entries)[0].event.unwrap();
        assert_eq!(label.as_str(), name);
    }
}

/// A wrong entry stays one event, with what is wrong with it. Nothing of a wrong name or id is kept: it could be a path.
#[test]
fn a_wrong_entry_is_told_and_not_left_out() {
    let good = json!({"cam": "a", "event": 1, "start_ms": START, "end_ms": START, "label": "wind"});
    let with = |key: &str, value: Value| {
        let mut entry = good.clone();
        entry[key] = value;
        entry
    };
    for (entry, camera, id, why) in [
        (with("cam", json!("/srv/a")), None, "1", "bad_camera"),
        (with("cam", json!("")), None, "1", "bad_camera"),
        (with("cam", json!(3)), None, "1", "bad_camera"),
        (json!("door"), None, "#1", "bad_camera"),
        (with("label", json!("windy")), Some("a"), "1", "bad_label"),
        (with("label", Value::Null), Some("a"), "1", "bad_label"),
        (with("start_ms", json!(-1)), Some("a"), "1", "bad_time"),
        (with("start_ms", json!("1")), Some("a"), "1", "bad_time"),
        (with("start_ms", Value::Null), Some("a"), "1", "bad_time"),
        (with("end_ms", json!(START - 1)), Some("a"), "1", "bad_time"),
        (with("end_ms", json!("1")), Some("a"), "1", "bad_time"),
        (with("end_ms", json!(i64::MAX)), Some("a"), "1", "bad_time"),
    ] {
        let expected = Labelled {
            camera: camera.map(str::to_owned),
            id: id.to_owned(),
            event: Err(why),
        };
        assert_eq!(parsed(&json!([entry])), [expected], "{entry}");
    }
    // An id that cannot be shown is replaced by the number of the entry, and does not spoil the event.
    for id in [json!("../x"), json!(-1), json!(1.5), Value::Null] {
        let events = parsed(&json!([good, with("event", id)]));
        assert_eq!(
            (events[1].id.as_str(), events[1].event.is_ok()),
            ("#2", true)
        );
    }
}

/// Of two entries for one event only the first counts, whatever the second says.
#[test]
fn an_event_is_counted_once_per_camera() {
    let entry = |cam: &str, event: Value, label: &str| json!({"cam": cam, "event": event, "start_ms": START, "label": label});
    let entries = json!([
        entry("a", json!(1), "wind"),
        entry("b", json!(1), "wind"),
        entry("a", json!("1"), "real"),
        entry("a", json!(2), "real"),
    ]);
    let wrong = parsed(&entries).into_iter().map(|entry| entry.event.err());
    assert_eq!(
        wrong.collect::<Vec<_>>(),
        [None, None, Some("duplicate_event"), None]
    );
}

#[test]
fn what_is_no_array_is_an_error() {
    for text in ["", "{}", "[", "null", "\u{fffd}"] {
        let result = labels(text.as_bytes());
        assert!(matches!(result, Err(InputError::NotLabels)), "{text}");
    }
    assert_eq!(labels(b"[]").unwrap(), []);
}
