//! Adversary round 2 (#420): the thread-local lookup budget under a panic, re-entrancy and reuse
//! of the same thread by the next open.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use wardenlens_core::storage::{
    IndexedSegment, SegmentFiles, SegmentId, SegmentIndex, SegmentOpenError, Tier,
};

use super::support::{Env, now};
use crate::{LookupError, RequestFiles, SegmentLookup, Storage};

#[derive(Debug)]
struct Probe {
    row: IndexedSegment,
    next: AtomicU32,
    budgets: Mutex<Vec<u32>>,
    /// Panic on this call number (1-based), if set.
    panic_on: Option<u32>,
    calls: AtomicU32,
    /// Open this other port inside the first call (re-entrancy).
    nested: Mutex<Option<(RequestFiles, SegmentId)>>,
}

impl SegmentLookup for Probe {
    fn get(&self, _: SegmentId) -> Result<Option<IndexedSegment>, LookupError> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let b = crate::scoped_budget(|| self.next.fetch_add(1, Ordering::SeqCst) + 1);
        self.budgets.lock().unwrap().push(b);
        if self.panic_on == Some(call) {
            panic!("lookup panics on purpose");
        }
        let nested = self.nested.lock().unwrap().take();
        if let Some((files, id)) = nested {
            let _ = files.open_segment(id);
        }
        Ok(Some(self.row.clone()))
    }
}

fn probe(env: &Env, id: SegmentId, panic_on: Option<u32>) -> Arc<Probe> {
    Arc::new(Probe {
        row: env.index.get(id).unwrap().unwrap(),
        next: AtomicU32::new(0),
        budgets: Mutex::new(Vec::new()),
        panic_on,
        calls: AtomicU32::new(0),
        nested: Mutex::new(None),
    })
}

fn files(env: &Env, lookup: Arc<dyn SegmentLookup>) -> RequestFiles {
    let hot = wardenlens_fsutil::RootDir::open(&env.hot).unwrap();
    let (mut lp, files) =
        Storage::open_on(hot, env.cfg(), env.index.clone(), env.usage.clone(), lookup).unwrap();
    lp.tick(now()).unwrap();
    files
}

/// A lookup that panics inside `open_segment` leaves no scope on the thread: the next call outside
/// an open is fresh, and the next open starts its own budget.
#[test]
fn r2_a_panicking_lookup_does_not_leak_its_budget_to_the_next_open_on_the_thread() {
    let env = Env::new();
    let id = env.row("cam-1", 0, 300, Tier::Hot);
    let p = probe(&env, id, Some(1));
    let f = files(&env, Arc::clone(&p) as Arc<dyn SegmentLookup>);
    let r = catch_unwind(AssertUnwindSafe(|| f.open_segment(id)));
    assert!(r.is_err());
    assert_eq!(crate::scoped_budget(|| 100_u32), 100, "no scope left behind");
    assert_eq!(crate::scoped_budget(|| 101_u32), 101, "no scope left behind");
    // The file is missing: one open reads twice, sharing one new budget.
    assert_eq!(f.open_segment(id).unwrap_err(), SegmentOpenError::NotFound);
    assert_eq!(*p.budgets.lock().unwrap(), [1, 2, 2]);
}

/// A lookup that opens another segment inside its own call (re-entrancy) does not clobber the
/// outer open's budget, and the inner open gets its own.
#[test]
fn r2_a_nested_open_inside_a_lookup_keeps_the_outer_budget() {
    let env = Env::new();
    let id = env.row("cam-1", 0, 300, Tier::Hot);
    let outer = probe(&env, id, None);
    let inner = probe(&env, id, None);
    inner.next.store(50, Ordering::SeqCst);
    let fi = files(&env, Arc::clone(&inner) as Arc<dyn SegmentLookup>);
    *outer.nested.lock().unwrap() = Some((fi, id));
    let fo = files(&env, Arc::clone(&outer) as Arc<dyn SegmentLookup>);
    assert_eq!(fo.open_segment(id).unwrap_err(), SegmentOpenError::NotFound);
    assert_eq!(*outer.budgets.lock().unwrap(), [1, 1]);
    assert_eq!(*inner.budgets.lock().unwrap(), [51, 51]);
}

/// Many opens reuse one thread (a blocking-pool thread): each starts its own budget.
#[test]
fn r2_every_open_on_a_reused_thread_starts_a_fresh_budget() {
    let env = Env::new();
    let id = env.row("cam-1", 0, 300, Tier::Hot);
    let p = probe(&env, id, None);
    let f = files(&env, Arc::clone(&p) as Arc<dyn SegmentLookup>);
    for _ in 0..50 {
        let _ = f.open_segment(id);
    }
    let b = p.budgets.lock().unwrap().clone();
    let want: Vec<u32> = (1..=50).flat_map(|n| [n, n]).collect();
    assert_eq!(b, want);
}
