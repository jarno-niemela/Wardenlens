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

fn files_with(env: &Env, lookup: &Arc<Scripted>) -> crate::RequestFiles {
    let hot = wardenlens_fsutil::RootDir::open(&env.hot).unwrap();
    let (mut lp, files) = Storage::open_on(
        hot,
        env.cfg(),
        env.index.clone(),
        env.usage.clone(),
        Arc::clone(lookup) as Arc<dyn SegmentLookup>,
    )
    .unwrap();
    lp.tick(now()).unwrap();
    files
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

/// The budget of one `open_segment` is shared by its two row reads (the re-read after `ENOENT`),
/// and the next `open_segment` starts a new one.
#[test]
fn the_re_read_shares_the_budget_of_its_open_and_the_next_open_starts_a_new_one() {
    #[derive(Debug)]
    struct Budgeted {
        row: IndexedSegment,
        budgets: Mutex<Vec<u32>>,
        next: Mutex<u32>,
    }
    impl SegmentLookup for Budgeted {
        fn get(&self, _: SegmentId) -> Result<Option<IndexedSegment>, LookupError> {
            let b = crate::scoped_budget(|| {
                let mut n = self.next.lock().unwrap();
                *n += 1;
                *n
            });
            self.budgets.lock().unwrap().push(b);
            Ok(Some(self.row.clone()))
        }
    }
    let env = Env::new();
    // A row whose file is missing: every open is ENOENT and reads the row twice.
    let id = env.row("cam-1", 0, 300, Tier::Hot);
    let row = env.index.get(id).unwrap().unwrap();
    let probe = Arc::new(Budgeted {
        row,
        budgets: Mutex::new(Vec::new()),
        next: Mutex::new(0),
    });
    let files = files_with(&env, &Scripted::new(Vec::new()))
        .with_lookup(Arc::clone(&probe) as Arc<dyn SegmentLookup>);
    for _ in 0..2 {
        assert_eq!(
            files.open_segment(id).unwrap_err(),
            SegmentOpenError::NotFound
        );
    }
    assert_eq!(*probe.budgets.lock().unwrap(), [1, 1, 2, 2]);
}

/// Outside an open every call is fresh; inside a scope the first value is kept, a budget of
/// another type is not mistaken for it, and a nested scope neither sees nor clobbers the outer.
#[test]
fn the_scope_keeps_the_first_budget_per_type_and_restores_the_outer_one() {
    use crate::files::LookupScope;
    assert_eq!(crate::scoped_budget(|| 7_u64), 7);
    assert_eq!(crate::scoped_budget(|| 8_u64), 8);
    {
        let _outer = LookupScope::enter();
        assert_eq!(crate::scoped_budget(|| 1_u64), 1);
        assert_eq!(crate::scoped_budget(|| 2_u64), 1, "kept");
        assert_eq!(crate::scoped_budget(|| 3_i8), 3, "another type is fresh");
        {
            let _inner = LookupScope::enter();
            assert_eq!(
                crate::scoped_budget(|| 4_u64),
                4,
                "a nested scope starts empty"
            );
            assert_eq!(crate::scoped_budget(|| 5_u64), 4);
        }
        assert_eq!(
            crate::scoped_budget(|| 6_u64),
            1,
            "the outer budget is back"
        );
    }
    assert_eq!(crate::scoped_budget(|| 9_u64), 9, "no scope again");
    // An inner scope that ends restores "inside a scope, nothing stored", not "no scope".
    let _outer = LookupScope::enter();
    drop(LookupScope::enter());
    assert_eq!(crate::scoped_budget(|| 10_u64), 10);
    assert_eq!(
        crate::scoped_budget(|| 11_u64),
        10,
        "still inside the outer scope"
    );
}
