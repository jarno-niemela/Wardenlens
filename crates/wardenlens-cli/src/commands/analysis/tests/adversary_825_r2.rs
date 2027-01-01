//! Second round of attacks on `analysis replay` (#825): what the check for two files at one time does not see, and the label parser.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde_json::Value;
use wardenlens_core::motion::Finding;

use super::super::event::{EventTime, Unjudged, judge};
use super::super::input::Segment;
use super::super::labels::labels;
use super::super::player::Player;
use super::event::{event, film, learned};
use super::run::{picture, pictures};
use super::{START, recording, write};

async fn verdict(dir: &Path, files: &[Segment], event: EventTime) -> Result<Finding, Unjudged> {
    let stop = Arc::new(AtomicBool::new(false));
    let mut player = Player::new(pictures(dir, ""), stop);
    let found = judge(&mut player, learned(), None, "door", files, event).await;
    found.unwrap().map(|judged| judged.finding)
}

/// Seconds 0 to 80, with the learned cloth from 60 to 62.
fn windy(dir: &Path) -> Segment {
    let (calm, near) = (picture(&[]), picture(&[(100, 100)]));
    let far = picture(&[(106, 100)]);
    film(dir, "first", 0, 80, |tick| match tick {
        300..310 if tick % 2 == 0 => &near,
        300..310 => &far,
        _ => &calm,
    })
}

/// The control: a file that begins after the first one ended, and is lost, takes nothing from the event.
#[tokio::test]
async fn a_lost_file_after_the_event_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let lost = Segment {
        path: dir.path().join("none"),
        start: START + 80_000,
    };
    let files = [windy(dir.path()), lost];
    let found = verdict(dir.path(), &files, event(60, 62)).await;
    assert_eq!(found, Ok(Finding::UsualMotion));
}

/// The clock went back: the second file begins at second 40, while the first one goes on to second 80. The second one is lost, so the
/// event can have been in it, and nobody can look.
#[tokio::test]
async fn an_event_that_a_lost_second_file_may_have_is_not_filtered() {
    let dir = tempfile::tempdir().unwrap();
    let first = windy(dir.path());
    let missing = dir.path().join("none");
    let damaged = write(dir.path(), "damaged", b"no recording");
    let mut wrong = Vec::new();
    for path in [missing, damaged] {
        let second = Segment {
            path,
            start: START + 40_000,
        };
        let files = [first.clone(), second];
        let found = verdict(dir.path(), &files, event(60, 62)).await;
        if found.is_ok() {
            wrong.push(found);
        }
    }
    assert_eq!(wrong, []);
}

/// Files of 10 s that each end 0.4 s after the next one began, as the reader allows at every border. No border shows a second twice.
#[tokio::test]
async fn small_overlaps_at_many_borders_are_no_second_video() {
    let dir = tempfile::tempdir().unwrap();
    let calm = picture(&[]);
    let files: Vec<_> = (0..5)
        .map(|n| film(dir.path(), &n.to_string(), n * 9600, 10, |_| &calm))
        .collect();
    // It needs seconds 12 to 39.4: three borders, 1.2 s in all.
    let found = verdict(dir.path(), &files, event(22, 34)).await;
    assert_ne!(
        found,
        Err(Unjudged::Lost(super::super::reader::Cause::Overlap))
    );
}

/// Three files at one time, the longest of which began first: the one in the middle must not hide it.
#[tokio::test]
async fn the_third_file_back_is_seen_too() {
    let dir = tempfile::tempdir().unwrap();
    let calm = picture(&[]);
    let long: Vec<_> = (0..40)
        .map(|n| (n * 2000, 200, vec![calm.as_slice(); 10]))
        .collect();
    let long = Segment {
        path: write(dir.path(), "long", &recording(&long)),
        start: START,
    };
    let short = |name: &str, at: i64| film(dir.path(), name, at, 4, |_| &calm);
    let (one, two) = (short("one", 10_000), short("two", 20_000));
    let last = film(dir.path(), "last", 30_000, 60, |_| &calm);
    let files = [long, one, two, last];
    let found = verdict(dir.path(), &files, event(65, 66)).await;
    let overlap = super::super::reader::Cause::Overlap;
    assert_eq!(found, Err(Unjudged::Lost(overlap)));
}

/// The label file is taken apart by hand. It must take what a JSON parser takes, with as many entries, and nothing else.
#[test]
fn the_labels_are_an_array_exactly_when_a_parser_says_so() {
    let parts = [
        "[",
        "]",
        "[",
        "]",
        ",",
        ",",
        " ",
        "\n",
        "{}",
        "1",
        "-",
        "null",
        "\"a\"",
        "\"]\"",
        "{\"cam\":\"a\"}",
        "[1,2]",
        ":",
        "x",
        "1.5e3",
        "\"\\\"\"",
        "\u{feff}",
        "\u{c}",
    ];
    let mut dice = 7_u64;
    let mut roll = |n: usize| {
        dice ^= dice << 13;
        dice ^= dice >> 7;
        dice ^= dice << 17;
        usize::try_from(dice >> 20).unwrap() % n
    };
    let mut arrays = 0;
    for _ in 0..200_000 {
        let mut text = if roll(4) > 0 {
            "[".to_owned()
        } else {
            String::new()
        };
        for _ in 0..roll(7) {
            text.push_str(parts[roll(parts.len())]);
        }
        if roll(4) > 0 {
            text.push(']');
        }
        // White space of ASCII that JSON does not have is no harm.
        let plain = text.replace('\u{c}', " ");
        let expected = match serde_json::from_str(&plain) {
            Ok(Value::Array(entries)) => Some(entries.len()),
            _ => None,
        };
        arrays += u32::from(expected.is_some());
        let found = labels(text.as_bytes()).ok().map(|entries| entries.len());
        assert!(
            found == expected || text != plain,
            "{text:?} {found:?} {expected:?}"
        );
    }
    assert!(arrays > 1000, "{arrays}");
}
