//! "Not a false alarm" (#841) when the transaction fails: what the error says about the row.

use wardenlens_core::events::{Change, EndReason, EventKind, FilterReason, Transition, Verdict};

use super::event_tests::{T, eid, ev};
use super::*;
use crate::error::IndexError;

const USUAL: Verdict = Verdict::Filtered(FilterReason::UsualMotion);

fn with_filtered(index: &mut Index) {
    let end = Some((T + 1_000, EndReason::Stopped));
    let mut parts = ev(1, "cam-a", EventKind::Motion, T, end).into_parts();
    parts.verdict = USUAL;
    let event = wardenlens_core::events::Event::new(parts).unwrap();
    let change = Change::Updated;
    index
        .apply_event(&Transition {
            seq: 1,
            change,
            event,
        })
        .unwrap();
}

#[test]
fn only_a_failed_commit_is_told_as_one() {
    let (_f, mut index) = open_new();
    with_filtered(&mut index);
    let trigger =
        |body: &str| format!("CREATE TEMP TRIGGER fail AFTER UPDATE ON events BEGIN {body}; END;");
    let verdict = |index: &Index| index.get_event(eid(1)).unwrap().unwrap().verdict();

    index
        .conn
        .execute_batch(&trigger("SELECT RAISE(ABORT, 'no')"))
        .unwrap();
    let before = index.make_event_real(eid(1)).unwrap_err();
    assert!(
        matches!(before, IndexError::Constraint { .. }),
        "{before:?}"
    );
    assert_eq!(verdict(&index), USUAL);
    index.conn.execute_batch("DROP TRIGGER fail").unwrap();

    // A deferred foreign key without its parent is refused by the COMMIT.
    index
        .conn
        .execute_batch(
            "PRAGMA foreign_keys = ON; CREATE TEMP TABLE parent (id INTEGER PRIMARY KEY); \
             CREATE TEMP TABLE child (id INTEGER REFERENCES parent (id) DEFERRABLE INITIALLY DEFERRED);",
        )
        .unwrap();
    index
        .conn
        .execute_batch(&trigger("INSERT INTO child VALUES (1)"))
        .unwrap();
    let commit = index.make_event_real(eid(1)).unwrap_err();
    assert!(
        matches!(
            commit,
            IndexError::CommitFailed {
                code: Some(rusqlite::ErrorCode::ConstraintViolation),
                ..
            }
        ),
        "{commit:?}"
    );
    index.conn.execute_batch("DROP TRIGGER fail").unwrap();

    // The connection can be used again.
    let real = index.make_event_real(eid(1)).unwrap().unwrap();
    assert_eq!(
        (real.verdict(), verdict(&index)),
        (Verdict::Real, Verdict::Real)
    );
}
