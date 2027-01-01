//! The way back from version 11 (#942), with the statements of `docs/deploy.md`, and forward again.

#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    reason = "integration-test helpers with small bounded values"
)]

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use rusqlite::Connection;
use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    Change, EndReason, Event, EventEnd, EventId, EventKind, EventParts, EventSource, EventSources,
    FilterReason, Transition, Verdict,
};
use wardenlens_core::time::UnixMs;
use wardenlens_index::Index;

const T: i64 = 1_700_000_000_000;

fn event(id: u64, verdict: Verdict) -> Event {
    let start = T + i64::try_from(id).unwrap() * 10_000;
    Event::new(EventParts {
        id: EventId::new(id).unwrap(),
        camera: CameraId::new("cam-a").unwrap(),
        kind: EventKind::Motion,
        sources: EventSources::of(EventSource::Onvif),
        started_at: UnixMs::new(start).unwrap(),
        end: EventEnd::Closed {
            at: UnixMs::new(start + 1_000).unwrap(),
            reason: EndReason::Stopped,
        },
        updated_at: UnixMs::new(start + 1_000).unwrap(),
        verdict,
    })
    .unwrap()
}

fn back_to_10() -> String {
    let doc = include_str!("../../../docs/deploy.md");
    let from = doc.split_once("**From 11 to 10.**").unwrap().1;
    let block = from.split_once("<<'SQL'\n").unwrap().1;
    block.split_once("\nSQL\n").unwrap().0.to_owned()
}

fn version(path: &Path) -> i64 {
    let raw = Connection::open(path).unwrap();
    raw.query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap()
}

/// A program from before does not know reason 5, so no row has it after the step back: these events are shown. Nothing else
/// changes, and the new program opens the index again.
#[test]
fn after_the_step_back_no_event_has_a_reason_that_the_older_program_does_not_know() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("index.db");
    let verdicts: Vec<_> = [Verdict::None, Verdict::Real]
        .into_iter()
        .chain(FilterReason::ALL.map(Verdict::Filtered))
        .collect();
    let mut index = Index::open(&path).unwrap();
    for (id, verdict) in (1..).zip(&verdicts) {
        let t = Transition {
            seq: 1,
            change: Change::Updated,
            event: event(id, *verdict),
        };
        index.apply_event(&t).unwrap();
    }
    drop(index);
    assert_eq!(version(&path), 11, "the older program refuses this");
    Connection::open(&path)
        .unwrap()
        .execute_batch(&back_to_10())
        .unwrap();
    assert_eq!(version(&path), 10);
    let index = Index::open(&path).unwrap();
    for (id, verdict) in (1..).zip(verdicts) {
        let want = match verdict {
            Verdict::Filtered(FilterReason::NotWatched) => Verdict::None,
            other => other,
        };
        let stored = index.get_event(EventId::new(id).unwrap()).unwrap();
        assert_eq!(stored, Some(event(id, want)));
    }
}
