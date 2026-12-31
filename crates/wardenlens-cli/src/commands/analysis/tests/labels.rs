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
        {"cam": "door", "event": "17b", "start_ms": START, "end_ms": START, "label": "cloth+streak", "note": "x"},
        {"cam": "yard", "event": 17, "start_ms": START, "end_ms": START + 9000, "label": "real"},
    ]);
    let entry = |camera: &str, id: &str, label, close| Labelled {
        camera: Some(camera.to_owned()),
        id: id.to_owned(),
        label: Some(label),
        event: Ok(EventTime {
            start: START,
            close,
        }),
    };
    let expected = [
        entry("door", "17", Label::Wind, START + 7000),
        entry("door", "17b", Label::ClothAndStreak, START + 5000),
        entry("yard", "17", Label::Real, START + 14_000),
    ];
    assert_eq!(parsed(&entries), expected);
}

#[test]
fn every_label_can_be_read() {
    for name in ["real", "wind", "streak", "cloth+streak", "nothing", "light"] {
        let entries = json!([{"cam": "a", "event": 1, "start_ms": START, "label": name}]);
        let label = parsed(&entries)[0].label;
        assert_eq!(label.map(Label::as_str), Some(name));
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
        (with("end_ms", Value::Null), Some("a"), "1", "no_end"),
        (
            json!({"cam": "a", "event": 1, "start_ms": START, "end": START, "label": "wind"}),
            Some("a"),
            "1",
            "no_end",
        ),
        (
            json!({"cam": "a", "event": 1, "end": START, "label": "wind"}),
            Some("a"),
            "1",
            "bad_time",
        ),
        (with("end_ms", json!("1")), Some("a"), "1", "bad_time"),
        (with("end_ms", json!(i64::MAX)), Some("a"), "1", "bad_time"),
    ] {
        let has_label = why != "bad_label" && entry.is_object();
        let expected = Labelled {
            label: has_label.then_some(Label::Wind),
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

/// The same entry again is not one more event, and two that disagree are none that can be judged.
#[test]
fn an_event_is_counted_once_per_camera() {
    let entry = |cam: &str, event: Value, label: &str| json!({"cam": cam, "event": event, "start_ms": START, "end_ms": START, "label": label});
    let entries = json!([
        entry("a", json!(1), "wind"),
        entry("b", json!(1), "wind"),
        entry("a", json!("1"), "real"),
        entry("a", json!(2), "real"),
        entry("a", json!(2), "real"),
        entry("a", json!(1), "wind"),
        // Nobody knows whether these are of one camera.
        entry("/a", json!(1), "wind"),
        entry("/b", json!(1), "real"),
    ]);
    let (wind, real) = (Some(Label::Wind), Some(Label::Real));
    let expected = [
        (wind, Some("contradiction")),
        (wind, None),
        (real, Some("contradiction")),
        (real, None),
        (None, Some("duplicate_event")),
        (None, Some("duplicate_event")),
        (wind, Some("bad_camera")),
        (real, Some("bad_camera")),
    ];
    let entries = parsed(&entries).into_iter();
    let told = entries.map(|entry| (entry.label, entry.event.err()));
    assert_eq!(told.collect::<Vec<_>>(), expected);
}

/// Whatever the order, each different entry of an event is counted once, and a repeated one never.
#[test]
fn the_order_of_the_entries_does_not_matter() {
    let of = |label: &str| json!({"cam": "a", "event": 1, "start_ms": START, "end_ms": START, "label": label});
    for order in [
        ["real", "real", "wind"],
        ["real", "wind", "real"],
        ["wind", "real", "real"],
    ] {
        let mut told: Vec<_> = parsed(&json!(order.map(of)))
            .into_iter()
            .map(|entry| (entry.label.map(Label::as_str), entry.event.err()))
            .collect();
        told.sort_unstable();
        let expected = [
            (None, Some("duplicate_event")),
            (Some("real"), Some("contradiction")),
            (Some("wind"), Some("contradiction")),
        ];
        assert_eq!(told, expected, "{order:?}");
    }
}

/// The service ends an event after an hour at most, so a longer one has a wrong time.
#[test]
fn an_event_of_more_than_an_hour_has_a_bad_time() {
    let hour = 3_600_000;
    for (length, why) in [(hour, None), (hour + 1, Some("bad_time"))] {
        let entry = json!({"cam": "a", "event": 1, "start_ms": START, "end_ms": START + length, "label": "wind"});
        assert_eq!(parsed(&json!([entry]))[0].event.err(), why, "{length}");
    }
}

/// The file is read whole, so what it can cost is bounded.
#[test]
fn too_many_entries_are_refused() {
    let entries = |count: usize| format!("[{}0]", "0,".repeat(count - 1));
    assert_eq!(labels(entries(100_000).as_bytes()).unwrap().len(), 100_000);
    let result = labels(entries(100_001).as_bytes());
    assert!(matches!(result, Err(InputError::NotLabels)));
}

#[test]
fn what_is_no_array_is_an_error() {
    for text in [
        "", "{}", "[", "null", "\u{fffd}", "[1,]", "[,1]", "[1 2]", "[1]]", "[1],", "[1", "[1,",
        "[x]", "[]]",
    ] {
        let result = labels(text.as_bytes());
        assert!(matches!(result, Err(InputError::NotLabels)), "{text}");
    }
    for text in ["[]", " [ ]\n"] {
        assert_eq!(labels(text.as_bytes()).unwrap(), []);
    }
    assert_eq!(labels(b"\n[ 1 , [2, {}] ,\t\"]\" ] ").unwrap().len(), 3);
}
