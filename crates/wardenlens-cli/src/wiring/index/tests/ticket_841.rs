//! #841: what "not a false alarm" did to the stored event, on the request-path handle.

use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    Change, EndReason, Event, EventEnd, EventId, EventKind, EventParts, EventSource, EventSources,
    EventStore, FilterReason, Transition, Verdict,
};
use wardenlens_index::IndexError;

use super::*;
use crate::wiring::index::events::{MadeReal, made};

const USUAL: Verdict = Verdict::Filtered(FilterReason::UsualMotion);

fn event(id: u64, kind: EventKind, verdict: Verdict) -> Event {
    let ms = |at| UnixMs::new(at).unwrap();
    Event::new(EventParts {
        id: EventId::new(id).unwrap(),
        camera: CameraId::new("cam-a").unwrap(),
        kind,
        sources: EventSources::of(EventSource::Onvif),
        started_at: ms(1_700_000_000_000),
        end: EventEnd::Closed {
            at: ms(1_700_000_001_000),
            reason: EndReason::Stopped,
        },
        updated_at: ms(1_700_000_001_000),
        verdict,
    })
    .unwrap()
}

#[tokio::test]
async fn only_the_first_word_841_changes_the_stored_event() {
    let fx = Fixture::new(spin);
    let motion = |verdict| event(1, EventKind::Motion, verdict);
    let person = event(2, EventKind::Person, Verdict::None);
    for e in [motion(USUAL), person.clone()] {
        let t = Transition {
            seq: 1,
            change: Change::Updated,
            event: e,
        };
        fx.index.apply(&t).await.unwrap();
    }
    let click = |id| fx.index.make_event_real(EventId::new(id).unwrap());
    let real = motion(Verdict::Real);
    assert_eq!(click(1).await, Ok(Some(MadeReal::Changed(real.clone()))));
    assert_eq!(click(1).await, Ok(Some(MadeReal::Unchanged(real))));
    assert_eq!(click(2).await, Ok(Some(MadeReal::Unchanged(person))));
    assert_eq!(click(3).await, Ok(None));
}

#[test]
fn only_after_a_failed_commit_841_it_is_not_known() {
    let was = || event(1, EventKind::Motion, USUAL);
    let real = event(1, EventKind::Motion, Verdict::Real);
    let op = "make event real";
    let commit = made(was(), Err(IndexError::CommitFailed { op, code: None }));
    assert_eq!(commit.unwrap(), Some(MadeReal::NotKnown(real.clone())));
    assert!(made(was(), Err(IndexError::Busy { op })).is_err());
    assert_eq!(
        made(was(), Ok(Some(real.clone()))).unwrap(),
        Some(MadeReal::Changed(real))
    );
}
