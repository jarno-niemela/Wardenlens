//! The append queue: bounded, and when full it drops to the next init segment or keyframe (ticket #305, criterion 4).

use super::*;
use crate::stream::{MAX_BOX, MAX_UNIT};

fn unit(kind: UnitKind, len: usize) -> Unit {
    Unit {
        kind,
        bytes: vec![0; len],
    }
}

fn init(len: usize) -> Unit {
    unit(UnitKind::Init, len)
}

fn key(len: usize) -> Unit {
    unit(UnitKind::Fragment { keyframe: true }, len)
}

fn delta(len: usize) -> Unit {
    unit(UnitKind::Fragment { keyframe: false }, len)
}

fn drain(queue: &mut AppendQueue) -> Vec<UnitKind> {
    std::iter::from_fn(|| queue.pop()).map(|u| u.kind).collect()
}

#[test]
fn units_come_out_in_order_and_the_byte_count_follows() {
    let mut q = AppendQueue::new();
    assert!(q.is_empty());
    assert_eq!(q.push(init(10)), Pushed::Queued);
    assert_eq!(q.push(key(20)), Pushed::Queued);
    assert_eq!(q.push(delta(30)), Pushed::Queued);
    assert_eq!((q.len(), q.bytes()), (3, 60));
    assert_eq!(q.pop().map(|u| u.bytes.len()), Some(10));
    assert_eq!(q.bytes(), 50);
    assert_eq!(
        drain(&mut q),
        [
            UnitKind::Fragment { keyframe: true },
            UnitKind::Fragment { keyframe: false }
        ]
    );
    assert_eq!(q.bytes(), 0);
    assert_eq!(q.pop(), None);
}

#[test]
fn a_full_queue_in_bytes_drops_to_the_next_keyframe() {
    let mut q = AppendQueue::new();
    q.push(init(100));
    q.push(key(MAX_QUEUE_BYTES - 100 - 50));
    q.push(delta(50));
    assert_eq!(q.bytes(), MAX_QUEUE_BYTES);
    // One byte more does not fit: the queued fragments go, the init stays, and the delta is refused.
    assert_eq!(q.push(delta(1)), Pushed::OverflowSkipping { dropped: 2 });
    assert!(q.is_skipping());
    assert_eq!((q.len(), q.bytes()), (1, 100));
    // Deltas keep being refused ...
    assert_eq!(q.push(delta(10)), Pushed::Skipped);
    assert_eq!(q.push(delta(10)), Pushed::Skipped);
    assert_eq!(q.len(), 1);
    // ... until a keyframe, which is queued behind the init.
    assert_eq!(q.push(key(10)), Pushed::Queued);
    assert!(!q.is_skipping());
    assert_eq!(q.push(delta(10)), Pushed::Queued);
    assert_eq!(
        drain(&mut q),
        [
            UnitKind::Init,
            UnitKind::Fragment { keyframe: true },
            UnitKind::Fragment { keyframe: false }
        ]
    );
}

#[test]
fn a_keyframe_that_overflows_the_queue_clears_it_and_resumes() {
    let mut q = AppendQueue::new();
    q.push(init(10));
    q.push(key(MAX_QUEUE_BYTES - 10));
    assert_eq!(q.push(key(1000)), Pushed::OverflowResumed { dropped: 1 });
    assert!(!q.is_skipping());
    assert_eq!((q.len(), q.bytes()), (2, 1010));
}

#[test]
fn the_byte_bound_is_exact() {
    let mut q = AppendQueue::new();
    assert_eq!(q.push(key(MAX_QUEUE_BYTES)), Pushed::Queued);
    assert_eq!(q.bytes(), MAX_QUEUE_BYTES);
    let mut q = AppendQueue::new();
    assert_eq!(
        q.push(delta(MAX_QUEUE_BYTES + 1)),
        Pushed::OverflowSkipping { dropped: 0 }
    );
    let mut q = AppendQueue::new();
    q.push(key(MAX_QUEUE_BYTES - 1));
    assert_eq!(q.push(delta(1)), Pushed::Queued);
    assert_eq!(q.push(delta(1)), Pushed::OverflowSkipping { dropped: 2 });
}

#[test]
fn the_largest_unit_a_stream_can_carry_fits_an_empty_queue() {
    // A sample is at most MAX_SAMPLE_LEN; the moof and the mdat header add about 120 bytes (ADR 0008 section 4), and
    // MAX_BOX allows 4 KiB for them. A keyframe of that size must be queued, or the stream could never start.
    const { assert!(MAX_QUEUE_BYTES >= MAX_UNIT && MAX_UNIT >= MAX_BOX) };
    let mut q = AppendQueue::new();
    assert_eq!(q.push(key(MAX_UNIT)), Pushed::Queued);
}

#[test]
fn a_full_queue_in_units_drops_to_the_next_keyframe() {
    let mut q = AppendQueue::new();
    q.push(init(1));
    for _ in 1..MAX_QUEUE_UNITS {
        assert_eq!(q.push(delta(1)), Pushed::Queued);
    }
    assert_eq!(q.len(), MAX_QUEUE_UNITS);
    assert_eq!(
        q.push(delta(1)),
        Pushed::OverflowSkipping {
            dropped: MAX_QUEUE_UNITS - 1
        }
    );
    assert_eq!(q.len(), 1);
    assert_eq!(q.push(key(1)), Pushed::Queued);
}

#[test]
fn a_new_init_segment_ends_a_skip_and_replaces_everything_that_was_queued() {
    let mut q = AppendQueue::new();
    q.push(init(5));
    q.push(key(MAX_QUEUE_BYTES - 5));
    q.push(delta(10));
    assert!(q.is_skipping());
    // The new init is queued even while skipping, and the old init goes with the old stream's fragments: at most one
    // init waits.
    // (the overflow already dropped the fragments; the old init is what the new one replaces)
    assert_eq!(q.push(init(7)), Pushed::OverflowResumed { dropped: 1 });
    assert!(!q.is_skipping());
    assert_eq!((q.len(), q.bytes()), (1, 7));
    assert_eq!(q.push(delta(1)), Pushed::Queued);
    // An init arriving over fragments drops them, and says so.
    let mut q = AppendQueue::new();
    q.push(init(5));
    q.push(key(5));
    q.push(delta(5));
    assert_eq!(q.push(init(9)), Pushed::OverflowResumed { dropped: 3 });
    assert_eq!(drain(&mut q), [UnitKind::Init]);
}

#[test]
fn many_inits_into_an_unopened_queue_leave_one() {
    // The player queues without appending until the `MediaSource` opens: N inits (and fragments between them) must not
    // pile up.
    let mut q = AppendQueue::new();
    for i in 0..(MAX_QUEUE_UNITS * 4) {
        q.push(init(100 + i));
        q.push(key(10));
        assert!(q.len() <= 2, "{} units after {i}", q.len());
        assert!(q.bytes() <= MAX_QUEUE_BYTES);
    }
    assert_eq!(q.push(init(1)), Pushed::OverflowResumed { dropped: 2 });
    assert_eq!((q.len(), q.bytes()), (1, 1));
}

#[test]
fn an_init_after_an_init_with_nothing_between_replaces_it() {
    let mut q = AppendQueue::new();
    assert_eq!(q.push(init(3)), Pushed::Queued);
    assert_eq!(q.push(init(4)), Pushed::OverflowResumed { dropped: 1 });
    assert_eq!(q.pop().map(|u| u.bytes.len()), Some(4));
    assert_eq!(q.pop(), None);
}

#[test]
fn the_largest_unit_fits_beside_a_waiting_init_segment() {
    // The reader emits an init of up to MAX_UNIT bytes and a fragment of up to MAX_UNIT bytes; a keyframe that large
    // must be queued behind a waiting init, or a stream whose init is slow to append could never start.
    const { assert!(MAX_QUEUE_BYTES >= 2 * MAX_UNIT) };
    let mut q = AppendQueue::new();
    q.push(init(MAX_UNIT));
    assert_eq!(q.push(key(MAX_UNIT)), Pushed::Queued);
    assert!(q.bytes() <= MAX_QUEUE_BYTES);
}

#[test]
fn an_init_waiting_to_be_appended_survives_every_overflow() {
    for refused in [delta(MAX_QUEUE_BYTES), key(MAX_QUEUE_BYTES + 1)] {
        let mut q = AppendQueue::new();
        q.push(init(64));
        q.push(delta(MAX_QUEUE_BYTES - 64));
        q.push(refused);
        assert_eq!(
            q.pop().map(|u| (u.kind, u.bytes.len())),
            Some((UnitKind::Init, 64))
        );
    }
}

#[test]
fn memory_stays_bounded_whatever_the_stream_sends() {
    // A reader that never drains: the byte and unit counts never pass their bounds, after every push.
    let mut q = AppendQueue::new();
    q.push(init(1000));
    for i in 0..5000_usize {
        let len = 1 + (i * 7919) % 400_000;
        let u = if i % 25 == 0 { key(len) } else { delta(len) };
        q.push(u);
        assert!(q.bytes() <= MAX_QUEUE_BYTES, "bytes at {i}");
        assert!(q.len() <= MAX_QUEUE_UNITS, "units at {i}");
        let counted: usize = q.items.iter().map(|u| u.bytes.len()).sum();
        assert_eq!(counted, q.bytes(), "the byte count at {i}");
    }
    assert!(q.items.front().is_some_and(Unit::is_init));
}

#[test]
fn what_is_appended_after_a_drop_can_always_start_a_decoder() {
    // After every push, the first fragment behind the init in the queue is a keyframe.
    let mut q = AppendQueue::new();
    q.push(init(1));
    let mut overflowed = false;
    for i in 0..3000_usize {
        let u = if i % 40 == 0 {
            key(300_000)
        } else {
            delta(300_000)
        };
        if !matches!(q.push(u), Pushed::Queued) {
            overflowed = true;
        }
        let first_fragment = q.items.iter().find(|u| !u.is_init());
        assert!(
            first_fragment.is_none_or(|u| u.kind == UnitKind::Fragment { keyframe: true }),
            "after push {i}"
        );
    }
    assert!(overflowed, "the test must reach the overflow branch");
    assert_eq!(drain(&mut q).first(), Some(&UnitKind::Init));
}
