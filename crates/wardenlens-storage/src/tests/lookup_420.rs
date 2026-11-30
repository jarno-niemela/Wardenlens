//! #420: the downloads' segment row comes from the lookup they are given, not from the index
//! handle the storage loop uses.

use std::sync::{Arc, Mutex};

use wardenlens_core::storage::{
    IndexedSegment, SegmentFiles, SegmentId, SegmentIndex, SegmentOpenError, Tier,
};

use super::support::{Env, now};
use crate::{LookupError, SegmentLookup, Storage};

/// Answers from a script and counts the calls; the real index is never asked.
#[derive(Debug)]
struct Scripted {
    answers: Mutex<Vec<Result<Option<IndexedSegment>, LookupError>>>,
    calls: Mutex<u32>,
}

impl Scripted {
    fn new(answers: Vec<Result<Option<IndexedSegment>, LookupError>>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers),
            calls: Mutex::new(0),
        })
    }

    fn calls(&self) -> u32 {
        *self.calls.lock().unwrap()
    }
}

impl SegmentLookup for Scripted {
    fn get(&self, _: SegmentId) -> Result<Option<IndexedSegment>, LookupError> {
        *self.calls.lock().unwrap() += 1;
        self.answers.lock().unwrap().remove(0)
    }
}

fn files_with(env: &Env, lookup: &Arc<Scripted>) -> crate::StorageFiles<super::support::TestIndex> {
    let (mut lp, files) =
        Storage::open_with(env.cfg(), env.index.clone(), env.usage.clone(), |r| r).unwrap();
    lp.tick(now()).unwrap();
    files.with_lookup(Arc::clone(lookup) as Arc<dyn SegmentLookup>)
}

/// One test per `LookupError` variant and per answer: unavailable is its own open error (the
/// route answers 503 with `Retry-After`), failed is an I/O error, none is not found.
#[test]
fn each_lookup_answer_has_its_own_open_error_and_the_index_is_not_asked() {
    let env = Env::new();
    let id = env.add("cam-1", 0, 300, Tier::Hot);
    let row = env.index.get(id).unwrap().unwrap();
    env.index.faults.lock().unwrap().gets = 0;
    let lookup = Scripted::new(vec![
        Err(LookupError::Unavailable),
        Err(LookupError::Failed),
        Ok(None),
        Ok(Some(row)),
    ]);
    let files = files_with(&env, &lookup);
    assert_eq!(
        files.open_segment(id).unwrap_err(),
        SegmentOpenError::IndexUnavailable
    );
    assert!(matches!(
        files.open_segment(id).unwrap_err(),
        SegmentOpenError::Io { kind } if kind == std::io::ErrorKind::Other
    ));
    assert_eq!(
        files.open_segment(id).unwrap_err(),
        SegmentOpenError::NotFound
    );
    let opened = files.open_segment(id).unwrap();
    assert_eq!((opened.len(), opened.tier()), (300, Tier::Hot));
    assert_eq!(lookup.calls(), 4);
    assert_eq!(
        env.index.faults.lock().unwrap().gets,
        0,
        "the downloads did not read through the index handle they were built on"
    );
}

/// The one re-read after `ENOENT` goes through the lookup too, and a lookup that is unavailable
/// on the re-read is `IndexUnavailable`, never a loop.
#[test]
fn the_re_read_after_enoent_uses_the_lookup() {
    let env = Env::new();
    let id = env.row("cam-1", 0, 300, Tier::Hot);
    let row = env.index.get(id).unwrap().unwrap();
    let lookup = Scripted::new(vec![Ok(Some(row)), Err(LookupError::Unavailable)]);
    let files = files_with(&env, &lookup);
    assert_eq!(
        files.open_segment(id).unwrap_err(),
        SegmentOpenError::IndexUnavailable
    );
    assert_eq!(lookup.calls(), 2, "one read and one re-read, no loop");
}
