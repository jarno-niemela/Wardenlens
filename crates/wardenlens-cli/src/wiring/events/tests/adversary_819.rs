//! Adversary, #819: the engine, the hub, its queue and the real index together. Verdicts early and
//! late, failed and repeated batches, sweeps and retention in between; at the end the store says what
//! the engine said last.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;

use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    Engine, EngineInput, EnginePolicy, Event, EventKind, EventSource, FilterReason, PrunePolicy,
    RawSignal, SignalState, Verdict,
};
use wardenlens_core::time::DurationMs;
use wardenlens_index::Index;

use super::super::hub::Hub;
use super::*;

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)) % n
    }
}

#[test]
#[expect(clippy::too_many_lines, reason = "one simulation")]
fn the_store_ends_with_the_last_verdict_and_end_of_every_event_whatever_the_queue_did() {
    let filtered = Verdict::Filtered(FilterReason::Streak);
    let cams = [
        CameraId::new("cam-a").unwrap(),
        CameraId::new("cam-b").unwrap(),
    ];
    let (mut late, mut pruned, mut repeated) = (0_u32, 0_u64, 0_u32);
    for seed in 0..30_u64 {
        let mut rng = Rng(seed);
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut idx = Index::open(&dir.path().join("index.db")).unwrap();
        let policy = EnginePolicy::new(
            DurationMs::from_secs(rng.below(2) * 5),
            DurationMs::from_secs(60),
        )
        .unwrap();
        let mut engine = Engine::new(policy, eid(1));
        let hub = Hub::new();
        let mut last: BTreeMap<EventId, Event> = BTreeMap::new();
        // The batch that failed: written again before anything newer, as the writer does.
        let mut failed: Vec<Transition> = Vec::new();
        let mut now = 0_u64;
        for step in 0..700_u64 {
            now += 200 + rng.below(1_500);
            let at = arrival(T0 + i64::try_from(now).unwrap(), now);
            let mut out = Vec::new();
            let camera = cams[usize::try_from(rng.below(2)).unwrap()].clone();
            if step == 699 {
                engine.step(EngineInput::Shutdown(at), &mut out);
            } else {
                for camera in cams.clone() {
                    engine.step(EngineInput::Analysis { camera, at }, &mut out);
                }
                let state = match rng.below(6) {
                    0 | 1 => Some(SignalState::Active),
                    2 | 3 => Some(SignalState::Inactive),
                    _ => None,
                };
                if let Some(state) = state {
                    let signal =
                        RawSignal::new(camera, EventKind::Motion, EventSource::Onvif, state, at);
                    engine.step(EngineInput::Signal(signal), &mut out);
                }
                for e in last.values().rev().take(8) {
                    let verdict = match (e.verdict(), rng.below(300)) {
                        (Verdict::Pending, 0..=200) => filtered,
                        (_, 298) => Verdict::Real,
                        (_, 299) => Verdict::None,
                        _ => continue,
                    };
                    let (id, camera) = (e.id(), e.camera().clone());
                    let input = EngineInput::Judged {
                        id,
                        camera,
                        verdict,
                        complete: false,
                        at,
                    };
                    engine.step(input, &mut out);
                }
            }
            for t in &out {
                late += u32::from(t.change == Change::Updated && !t.event.is_open());
                last.insert(t.event.id(), t.event.clone());
            }
            hub.publish(out);
            let mut open: Vec<EventId> = engine.open_events().map(|e| e.id).collect();
            open.sort_unstable();
            assert_eq!(hub.open_ids(), open, "seed {seed} step {step}");
            match rng.below(10) {
                // The writer: a batch, which may fail, or commit and still be written again.
                0..=2 => {
                    if failed.is_empty() {
                        failed = hub.take_batch(1 + usize::try_from(rng.below(6)).unwrap());
                    }
                    let fate = rng.below(3);
                    if fate > 0 {
                        idx.apply_events(&failed).unwrap();
                    }
                    if fate == 2 {
                        hub.finish(failed.drain(..).map(|t| t.event.id()));
                    } else {
                        repeated += u32::from(!failed.is_empty());
                    }
                }
                3 => {
                    let wall = ms(T0 + i64::try_from(now).unwrap() + 1_000_000);
                    let swept = idx.sweep_orphan_events(&hub.keep_ids(), wall).unwrap();
                    assert_eq!(swept, 0, "seed {seed}: the sweep closed a live event");
                }
                4 if rng.below(4) == 0 => {
                    let r = idx.prune_events(&PrunePolicy::default(), at.wall).unwrap();
                    pruned += r.filtered;
                }
                _ => {}
            }
        }
        idx.apply_events(&failed).unwrap();
        idx.apply_events(&hub.take_batch(100_000)).unwrap();
        for (id, e) in &last {
            match idx.get_event(*id).unwrap() {
                Some(row) => {
                    assert_eq!((row.verdict(), row.end()), (e.verdict(), e.end()), "{seed}");
                }
                None => assert!(e.verdict().filter_reason().is_some(), "{seed}: lost {e:?}"),
            }
        }
    }
    assert!(
        late > 100 && pruned > 20 && repeated > 100,
        "{late} {pruned} {repeated}"
    );
}
