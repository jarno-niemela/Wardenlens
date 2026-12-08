//! Measurements ADR 0007 assigns to the events service (section 2 "Worst cases", the downstream
//! tickets row, open risk 6). **All `#[ignore]`d**: they measure real time on real threads (and the
//! last one a real SQLite file in a temporary directory), so they run only on request:
//!
//! ```text
//! nice -n 15 cargo test -p wardenlens-cli --release --bin wardenlens -- --ignored --nocapture bench_
//! ```
//!
//! Synthetic data only; no camera, no vault, no network. Each prints its numbers; none asserts a
//! bound (a bound on a shared host would be a flaky test, TEST-5). Normal runs never execute them.

#![expect(
    clippy::print_stderr,
    reason = "a measurement prints its numbers; it runs only on request"
)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

use wardenlens_core::events::EventSubscribe;
use wardenlens_core::recording::SegmentRecord;
use wardenlens_core::storage::{SegmentIndex, Tier};

use super::super::hub::Hub;
use super::*;

/// The sample at `permille` thousandths (990 is the p99), by nearest rank.
fn percentile(sorted: &[Duration], permille: usize) -> Duration {
    let rank = sorted.len().saturating_mul(permille).div_ceil(1_000);
    sorted
        .get(rank.clamp(1, sorted.len().max(1)).saturating_sub(1))
        .copied()
        .unwrap_or_default()
}

fn summary(name: &str, mut samples: Vec<Duration>) {
    samples.sort();
    let over = samples
        .iter()
        .filter(|d| **d > Duration::from_millis(1))
        .count();
    eprintln!(
        "{name}: n={} p50={:?} p99={:?} max={:?} over_1ms={over}",
        samples.len(),
        percentile(&samples, 500),
        percentile(&samples, 990),
        samples.last().copied().unwrap_or_default(),
    );
}

/// ADR 0007 section 2, "the pathological step": 65,544 transitions in one `publish`, with eight
/// feeds attached. Reports the hold (the whole call) and the wait of `subscribe` calls issued by
/// another thread while it runs; for the open step also the rebuild of the 65,544-event snapshot
/// that the first `subscribe` after it pays.
#[test]
#[ignore = "a measurement (real time); run on request"]
fn bench_the_pathological_step_hold_and_a_subscribe_inside_it() {
    let n: u64 = 65_544;
    for label in ["opened", "closed"] {
        let make = |seq: u64, id: u64| {
            if label == "opened" {
                opened(seq, id)
            } else {
                closed(seq, id)
            }
        };
        let hub = Arc::new(Hub::new());
        let _feeds: Vec<_> = (0..8).map(|_| hub.subscribe()).collect();
        let step: Vec<Transition> = (1..=n).map(|i| make(i, i)).collect();
        let epoch = Instant::now();
        let running = Arc::new(AtomicBool::new(true));
        let go = Arc::new(Barrier::new(2));
        let prober = {
            let (hub, running, go) = (Arc::clone(&hub), Arc::clone(&running), Arc::clone(&go));
            thread::spawn(move || {
                go.wait();
                let mut calls: Vec<(Duration, Duration)> = Vec::new();
                while running.load(Ordering::SeqCst) {
                    let start = epoch.elapsed();
                    let sub = hub.subscribe();
                    let took = epoch.elapsed().saturating_sub(start);
                    drop(sub);
                    calls.push((start, took));
                }
                calls
            })
        };
        go.wait();
        thread::sleep(Duration::from_millis(50));
        let begin = epoch.elapsed();
        hub.publish(step);
        let end = epoch.elapsed();
        thread::sleep(Duration::from_millis(50));
        running.store(false, Ordering::SeqCst);
        let calls = prober.join().unwrap();
        let inside_or_after: Vec<Duration> = calls
            .iter()
            .filter(|(start, _)| *start >= begin.saturating_sub(Duration::from_millis(1)))
            .map(|(_, took)| *took)
            .collect();
        let worst_inside = calls
            .iter()
            .filter(|(start, _)| *start >= begin && *start <= end)
            .map(|(_, took)| *took)
            .max()
            .unwrap_or_default();
        let worst_after = calls
            .iter()
            .filter(|(start, _)| *start > end)
            .map(|(_, took)| *took)
            .max()
            .unwrap_or_default();
        eprintln!(
            "step {label}: transitions={n} hold={:?} worst subscribe issued inside the step={worst_inside:?} \
             (worst after it, incl. the snapshot rebuild={worst_after:?}) calls={}",
            end.saturating_sub(begin),
            inside_or_after.len(),
        );
    }
}

/// ADR 0007 section 2 "Resync at the connection cap" and "`subscribe` blocks a tokio worker": 64
/// threads call `subscribe` at the same moment, 300 rounds, with the open set at 8,192 events and
/// one transition published before each round so that every round's first call rebuilds the
/// snapshot. The p99 over all calls says whether `subscribe` needs `block_in_place` (> 1 ms).
#[test]
#[ignore = "a measurement (real time); run on request"]
fn bench_subscribe_under_a_64_socket_resync_storm() {
    const SOCKETS: usize = 64;
    const ROUNDS: u64 = 300;
    let hub = Arc::new(Hub::new());
    hub.publish((1..=8_192_u64).map(|i| opened(i, i)).collect());
    let start = Arc::new(Barrier::new(SOCKETS + 1));
    let done = Arc::new(Barrier::new(SOCKETS + 1));
    let threads: Vec<_> = (0..SOCKETS)
        .map(|_| {
            let (hub, start, done) = (Arc::clone(&hub), Arc::clone(&start), Arc::clone(&done));
            thread::spawn(move || {
                let mut waits = Vec::new();
                for _ in 0..ROUNDS {
                    start.wait();
                    let t = Instant::now();
                    let sub = hub.subscribe();
                    waits.push(t.elapsed());
                    drop(sub);
                    done.wait();
                }
                waits
            })
        })
        .collect();
    for round in 0..ROUNDS {
        // One transition: the snapshot is dirty, so the first caller rebuilds 8,192 entries.
        hub.publish(vec![updated(10_000 + round, 1 + round)]);
        start.wait();
        done.wait();
    }
    let mut all = Vec::new();
    for t in threads {
        all.extend(t.join().unwrap());
    }
    summary("subscribe, 64 sockets at once, 8,192 open", all);
}

/// ADR 0007 open risk 6, the writer's contribution: the latency of a recorder's `insert` on the
/// real index file (the bare lock, as the recorders take it) with and without the event writer
/// running flat out on the same index (batches of 256 entries, as fast as it can commit).
#[test]
#[ignore = "a measurement (real time, a real SQLite file); run on request"]
fn bench_a_recorder_insert_with_the_event_writer_running() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    for with_writer in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        std::fs::create_dir(&state).unwrap();
        std::fs::set_permissions(&state, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .unwrap();
        let index = wardenlens_index::Index::open(&state.join("index.db")).unwrap();
        let (shared, mut background) = super::super::super::index::handles(index);
        let hub = Arc::new(Hub::new());
        let stop = CancelToken::new();
        let writer = with_writer.then(|| {
            runtime.spawn(super::super::writer::run(
                Arc::new(shared),
                Arc::clone(&hub),
                super::super::writer::Settings::default(),
                stop.clone(),
            ))
        });
        let feeding = Arc::new(AtomicBool::new(with_writer));
        let feeder = {
            let (hub, feeding) = (Arc::clone(&hub), Arc::clone(&feeding));
            thread::spawn(move || {
                let mut id = 1_u64;
                while feeding.load(Ordering::SeqCst) {
                    // 128 opens then their closes: 256 entries, a full batch, never idle.
                    let opens: Vec<Transition> = (id..id + 128).map(|i| opened(i, i)).collect();
                    hub.publish(opens);
                    let closes: Vec<Transition> =
                        (id..id + 128).map(|i| closed(1_000_000 + i, i)).collect();
                    hub.publish(closes);
                    id += 128;
                    while hub.queued() > 4_096 && feeding.load(Ordering::SeqCst) {
                        thread::sleep(Duration::from_millis(1));
                    }
                }
                id
            })
        };
        thread::sleep(Duration::from_millis(200));
        let mut samples = Vec::new();
        let started = 1_700_000_000_000_i64;
        for i in 0..1_000_i64 {
            let record = SegmentRecord::new(
                cam("cam-rec"),
                ms(started + i * 10_000),
                10_000,
                4_000_000,
                300,
            );
            let t = Instant::now();
            background.insert(&record, Tier::Hot).unwrap();
            samples.push(t.elapsed());
            thread::sleep(Duration::from_millis(5));
        }
        feeding.store(false, Ordering::SeqCst);
        let events = feeder.join().unwrap();
        stop.cancel();
        if let Some(w) = writer {
            let counters = runtime.block_on(w).unwrap();
            eprintln!(
                "  writer counters: {counters:?}, events fed: {}",
                events - 1
            );
        }
        summary(
            if with_writer {
                "recorder insert, writer running flat out"
            } else {
                "recorder insert, no writer (baseline)"
            },
            samples,
        );
    }
}
