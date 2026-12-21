//! Adversary round 1 of #685: the remembering live-edge policy (`stream::edge::decide_remembering`).
//!
//! Attacks: equivalence with a naive oracle over arbitrary tick sequences (it may only ever *remove* a seek of `decide`,
//! and only on a remembered end), a multi-tick simulation of a player whose stream stalls and recovers (no wedge: once
//! media flows again the playhead is back at the live edge), and the recovery shapes named in the brief (new media in a
//! new range after a loss gap, an end that moves back, a fresh memory for a new pipe).

#![cfg(not(target_arch = "wasm32"))]

use proptest::prelude::*;
use wardenlens_ui::stream::edge::{
    Decision, EdgeMemory, MAX_LAG, SAME_EDGE, SEEK_BEHIND, decide, decide_remembering,
};

fn run(ticks: &[(f64, Vec<(f64, f64)>)]) -> Vec<Decision> {
    let mut memory = EdgeMemory::default();
    ticks
        .iter()
        .map(|(current, buffered)| {
            let (d, next) = decide_remembering(memory, *current, buffered);
            memory = next;
            d
        })
        .collect()
}

/// The naive oracle, written independently: remember the newest end at every seek actually made; a seek of `decide` is
/// dropped exactly when that end is within `SAME_EDGE` of the one remembered.
fn oracle(ticks: &[(f64, Vec<(f64, f64)>)]) -> Vec<Decision> {
    let mut last: Option<f64> = None;
    let mut out = Vec::new();
    for (current, buffered) in ticks {
        let d = decide(*current, buffered);
        match (d.seek_to, buffered.last()) {
            (Some(_), Some(&(_, end))) => {
                if last.is_some_and(|l| (l - end).abs() <= SAME_EDGE) {
                    out.push(Decision {
                        seek_to: None,
                        rate: 1.0,
                    });
                } else {
                    last = Some(end);
                    out.push(d);
                }
            }
            _ => out.push(d),
        }
    }
    out
}

fn ranges() -> impl Strategy<Value = Vec<(f64, f64)>> {
    // Up to three sorted, disjoint ranges on a 0.05 s grid, so ends repeat across ticks often (the held branch is hit).
    proptest::collection::vec((0u32..40, 1u32..40), 0..4).prop_map(|v| {
        let mut t = 0.0;
        v.into_iter()
            .map(|(gap, len)| {
                let s = t + f64::from(gap) * 0.05;
                let e = s + f64::from(len) * 0.05;
                t = e;
                (s, e)
            })
            .collect()
    })
}

fn tick() -> impl Strategy<Value = (f64, Vec<(f64, f64)>)> {
    (0u32..200, ranges()).prop_map(|(c, r)| (f64::from(c) * 0.05, r))
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 2000, ..ProptestConfig::default() })]

    /// Equivalence with the naive oracle, and the policy never seeks where `decide` would not, nor anywhere else.
    #[test]
    fn remembering_equals_the_naive_oracle_and_only_removes_seeks(ticks in proptest::collection::vec(tick(), 1..40)) {
        let got = run(&ticks);
        let want = oracle(&ticks);
        for (i, ((g, w), (c, b))) in got.iter().zip(&want).zip(&ticks).enumerate() {
            prop_assert_eq!(g.seek_to.map(f64::to_bits), w.seek_to.map(f64::to_bits), "tick {}", i);
            prop_assert_eq!(g.rate.to_bits(), w.rate.to_bits(), "tick {}", i);
            let plain = decide(*c, b);
            if g.seek_to.is_some() {
                prop_assert_eq!(g.seek_to.map(f64::to_bits), plain.seek_to.map(f64::to_bits));
            }
        }
    }
}

/// The held branch is reachable by the generator (TEST-8: count hits, require more than 0).
#[test]
fn the_generator_reaches_the_held_branch() {
    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;
    let mut runner = TestRunner::deterministic();
    let strat = proptest::collection::vec(tick(), 1..40);
    let mut held = 0;
    for _ in 0..500 {
        let ticks = strat.new_tree(&mut runner).unwrap().current();
        let got = run(&ticks);
        held += ticks
            .iter()
            .zip(&got)
            .filter(|((c, b), g)| decide(*c, b).seek_to.is_some() && g.seek_to.is_none())
            .count();
    }
    assert!(held > 0, "the generator never reached a held seek");
}

/// A simulated player over 3000 ticks (5 minutes): 10 fps media arrives in 1 s fragments, with outages of 0 to 20 s. The
/// playhead plays at the decided rate and, as Chrome does, runs up to 0.05 s past the buffered end before it stalls. Seeks
/// land at once. Invariants: never two seeks on the same end; after every outage, once media flowed again for 3 s, the
/// playhead is within `MAX_LAG` of the end (no wedge).
#[test]
fn a_stream_that_stalls_and_recovers_returns_to_the_live_edge_every_time() {
    let poll = 0.1;
    let mut current = 0.0_f64;
    let mut end = 0.0_f64;
    let mut memory = EdgeMemory::default();
    let mut seek_ends: Vec<f64> = Vec::new();
    // Outage lengths in ticks, deterministic but irregular.
    let outages = [0u32, 30, 5, 200, 0, 11, 70, 1, 150, 40];
    let mut flowing_for = 0u32;
    let mut outage_left = 0u32;
    let mut next_outage = 0usize;
    let mut checked = 0;
    for t in 0..3000u32 {
        // Media: one fragment of 1 s every 10 ticks while flowing.
        if outage_left > 0 {
            outage_left -= 1;
            flowing_for = 0;
        } else {
            flowing_for += 1;
            if t % 10 == 0 {
                end += 1.0;
            }
            if t % 97 == 96 {
                outage_left = outages[next_outage % outages.len()];
                next_outage += 1;
            }
        }
        let buffered = if end > 0.0 { vec![(0.0, end)] } else { vec![] };
        let (d, next) = decide_remembering(memory, current, &buffered);
        memory = next;
        if let Some(target) = d.seek_to {
            assert!(
                !seek_ends.iter().any(|e| (e - end).abs() <= SAME_EDGE),
                "tick {t}: a second seek on end {end}"
            );
            seek_ends.push(end);
            current = target;
        }
        // Play: Chrome runs a little past the end, then stops.
        current = (current + poll * d.rate).min(end + 0.05);
        if flowing_for == 30 {
            checked += 1;
            assert!(
                end - current <= MAX_LAG && current <= end + 0.05,
                "tick {t}: wedged after recovery, playhead {current}, end {end}"
            );
        }
    }
    assert!(
        checked >= 5,
        "the simulation checked only {checked} recoveries"
    );
}

/// A stall, then the stream resumes after a loss gap: the new media is a new range ahead of the old end. The playhead,
/// stuck a little past the old end, is outside every range; the new end is new, so it seeks into the new range.
#[test]
fn new_media_after_a_loss_gap_is_reached() {
    let old = vec![(0.0, 2.0)];
    let gap = vec![(0.0, 2.0), (3.0, 3.1)];
    let got = run(&[(2.02, old.clone()), (2.02, old), (2.02, gap)]);
    assert!(got[0].seek_to.is_some());
    assert!(got[1].seek_to.is_none());
    assert_eq!(got[2].seek_to, Some(3.0), "{got:?}");
}

/// After a seek made at an end, new media that grows the end only by less than `SAME_EDGE` (one microsecond) is not "new
/// media": documented tolerance. Growth of one frame (0.1 s at 10 fps, or 1/120 s at 120 fps) always is.
#[test]
fn one_frame_of_new_media_at_any_common_frame_rate_unholds() {
    for fps in [1.0, 5.0, 10.0, 25.0, 30.0, 60.0, 120.0, 240.0] {
        // A stream whose timestamps are large (a camera clock in seconds since boot, a day in).
        let base = 86_400.0;
        let a = vec![(base, base + 2.0)];
        let b = vec![(base, base + 2.0 + 1.0 / fps)];
        let got = run(&[
            (base + 2.02, a.clone()),
            (base + 2.02, a),
            (base + 2.02 + 1.0 / fps, b),
        ]);
        assert!(got[1].seek_to.is_none(), "fps {fps}");
        assert!(
            got[2].seek_to.is_some(),
            "fps {fps}: one new frame did not count as new media: {got:?}"
        );
    }
}

/// The seek target after a held stall that resumes: `end - SEEK_BEHIND` of the new end, never the old one.
#[test]
fn the_seek_after_recovery_targets_the_new_end() {
    let a = vec![(0.0, 2.0)];
    let b = vec![(0.0, 6.0)];
    let got = run(&[(2.05, a.clone()), (2.05, a), (2.05, b)]);
    assert_eq!(got[2].seek_to, Some(6.0 - SEEK_BEHIND));
}

/// A fresh `EdgeMemory` (a new pipe) seeks on the very end an old memory would have held on.
#[test]
fn a_fresh_memory_is_not_held() {
    let r = vec![(0.0, 2.0)];
    let (_, old) = decide_remembering(EdgeMemory::default(), 2.02, &r);
    assert!(decide_remembering(old, 2.02, &r).0.seek_to.is_none());
    assert!(
        decide_remembering(EdgeMemory::default(), 2.02, &r)
            .0
            .seek_to
            .is_some()
    );
}
