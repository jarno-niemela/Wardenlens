//! Property tests of the engine (TEST-9, P11): for any signal sequence the per-key invariants hold,
//! the output equals the naive oracle's and does not depend on the tick schedule, and the same
//! signals interleaved differently across cameras give the same per-camera result.

use proptest::prelude::*;

use super::harness::*;
use super::oracle::run_oracle;
use super::*;
use crate::events::{Change, EventKind};

/// A generated run: the policy, the inputs and the time of the last one.
#[derive(Debug, Clone)]
struct Case {
    burst: u64,
    hold: u64,
    max: u64,
    evs: Vec<Ev>,
    last: u64,
}

impl Case {
    fn policy(&self) -> EnginePolicy {
        policy(self.hold, self.max, self.burst)
    }
    /// Far enough past the last input that every deadline has passed.
    fn end(&self) -> u64 {
        self.last + 2 * self.max + 100_000
    }
    fn stop(&self) -> u64 {
        self.last + 60_000
    }
}

type RawEv = (u8, u64, u8, u8, u8, u8);

fn kind_of(i: u8) -> EventKind {
    if i == 0 { MOTION } else { PERSON }
}

/// Builds the inputs from raw draws: a gap class and gap, camera, kind, source and action.
fn build(
    burst: u64,
    hold: u64,
    max: u64,
    raw: &[RawEv],
    cams: u8,
    coarse: bool,
    storm: bool,
) -> Case {
    let mut t = 0u64;
    let mut evs = Vec::new();
    for (class, gap, cam, kind, src, act_i) in raw {
        let mut g = match class % 20 {
            _ if storm => gap % 400,
            0..=1 => gap % 150_000,
            2..=9 => gap % 30_000,
            _ => gap % 3000,
        };
        if coarse {
            g = g / 1000 * 1000;
        }
        t += g;
        let cam = char::from(b'a' + cam % cams);
        let input = match act_i % 9 {
            n if storm => sig(
                cam,
                MOTION,
                src % 2,
                if n < 5 { Op::Active } else { Op::Inactive },
            ),
            0..=3 => sig(cam, kind_of(kind % 2), src % 3, Op::Active),
            4..=6 => sig(cam, kind_of(kind % 2), src % 3, Op::Inactive),
            7 => In::Lost { cam, src: src % 3 },
            _ => sig(cam, kind_of(kind % 2), src % 3, Op::Pulse),
        };
        evs.push(at(t, input));
    }
    Case {
        burst,
        hold,
        max,
        evs,
        last: t,
    }
}

fn arb_case(cams: u8, coarse: bool) -> impl Strategy<Value = Case> {
    // 3 in 4 cases are broad; 1 in 4 is a storm (a burst of one or two, quick activities, a short or zero
    // hold) so the pending queue fills and coalesces.
    (
        prop_oneof![7 => 1u64..=3, 3 => 1u64..=10],
        prop::sample::select(vec![0u64, 1, 1000, 5000, 60_000]),
        prop::sample::select(vec![60_000u64, 600_000]),
        prop::collection::vec(
            (
                any::<u8>(),
                any::<u64>(),
                any::<u8>(),
                any::<u8>(),
                any::<u8>(),
                any::<u8>(),
            ),
            10..45,
        ),
    )
        .prop_map(move |(burst, hold, max, raw)| build(burst, hold, max, &raw, cams, coarse, false))
}

fn arb_storm(cams: u8) -> impl Strategy<Value = Case> {
    (
        1u64..=2,
        prop::sample::select(vec![0u64, 1000]),
        prop::collection::vec(
            (
                any::<u8>(),
                any::<u64>(),
                any::<u8>(),
                any::<u8>(),
                any::<u8>(),
                any::<u8>(),
            ),
            20..60,
        ),
    )
        .prop_map(move |(burst, hold, raw)| build(burst, hold, 600_000, &raw, cams, false, true))
}

fn arb_any(cams: u8, coarse: bool) -> impl Strategy<Value = Case> {
    prop_oneof![3 => arb_case(cams, coarse), 1 => arb_storm(cams)]
}

fn no_tick(c: &Case) -> Vec<Rec> {
    run(c.policy(), &c.evs, None, c.end())
}

fn ticked(c: &Case, period: u64, first: u64) -> Vec<Rec> {
    run_raw(
        c.policy(),
        &c.evs,
        Some(period),
        Some(first),
        c.stop(),
        c.end(),
    )
    .iter()
    .map(rec)
    .collect()
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 96, ..ProptestConfig::default() })]

    /// Events per key never overlap, every Opened is Closed by a later now, ended >= started,
    /// the duration stays within max_open, sources never shrink, seq counts 1, 2, 3 ...
    #[test]
    fn per_key_invariants_hold_for_any_signal_sequence(c in arb_any(2, false)) {
        let out = no_tick(&c);
        check(&out, c.max, &format!("{c:?}"));
    }

    /// The real engine equals the naive linear-scan oracle, with and without ticks.
    #[test]
    fn engine_equals_the_naive_oracle(c in arb_any(2, false)) {
        let want = norm(run_oracle(c.hold, c.max, c.burst, &c.evs, None, c.end()));
        prop_assert_eq!(norm(no_tick(&c)), want.clone());
        let got = norm(ticked(&c, 997, 997));
        prop_assert_eq!(got, want);
    }

    /// Wall-clock steps (NTP, a hostile camera clock) never break the model: with every third input's
    /// wall time moved by up to +-2.8 hours, the engine still equals the oracle, builds only valid
    /// events (`run_raw` asserts none was refused), and every record ends within the stored cap.
    #[test]
    fn wall_clock_steps_never_break_the_model(c in arb_any(2, false)) {
        let mut stepped = c.clone();
        for (i, ev) in stepped.evs.iter_mut().enumerate() {
            if i % 3 == 0 {
                let skew = i64::try_from(u64::try_from(i).unwrap() * 7_919_011 % 20_000_001).unwrap() - 10_000_000;
                ev.1 = Some(i64::try_from(ev.0).unwrap() + skew);
            }
        }
        let got = run(stepped.policy(), &stepped.evs, None, stepped.end());
        check_with(&got, 3_600_000, &format!("{stepped:?}"), false);
        let want = run_oracle(stepped.hold, stepped.max, stepped.burst, &stepped.evs, None, stepped.end());
        prop_assert_eq!(norm(got), norm(want));
    }

    /// Tick-phase independence (F fuzz): the normalised output equals the no-tick run at every period
    /// and two phases.
    #[test]
    fn output_does_not_depend_on_the_tick_schedule(c in arb_any(2, false)) {
        let base = norm(no_tick(&c));
        for p in [7u64, 250, 997, 3001, 150_000] {
            for first in [p, p / 3 + 1] {
                prop_assert_eq!(&base, &norm(ticked(&c, p, first)), "period {} first {}", p, first);
            }
        }
    }

    /// The same signals interleaved differently across cameras give the same per-camera result:
    /// inputs that arrive at the same monotonic instant on different cameras are reordered (each
    /// camera's own order is kept), and every camera's records equal a run of that camera alone.
    /// Only reorders that preserve monotonic order are valid interleavings: an input that arrives
    /// after a later mono is clamped to the engine clock by design (S8), so such a reorder changes
    /// the input itself, not just the interleaving.
    #[test]
    fn interleaving_across_cameras_does_not_change_a_cameras_result(
        c in arb_any(3, true),
        prio in prop::sample::subsequence(vec![0u8, 1, 2], 3).prop_shuffle(),
    ) {
        let mut reordered: Vec<Ev> = Vec::new();
        let mut i = 0;
        while i < c.evs.len() {
            let mut j = i;
            while j < c.evs.len() && c.evs[j].0 == c.evs[i].0 { j += 1; }
            let mut group: Vec<Ev> = c.evs[i..j].to_vec();
            let rank = |e: &Ev| -> usize {
                let cam = match e.2 { In::Sig { cam, .. } | In::Lost { cam, .. } => cam, _ => 'a' };
                prio.iter().position(|p| *p == u8::try_from(cam).unwrap() - b'a').unwrap_or(0)
            };
            group.sort_by_key(rank); // stable: a camera's own order is kept
            reordered.extend(group);
            i = j;
        }
        let a = run(c.policy(), &c.evs, None, c.end());
        let b = run(c.policy(), &reordered, None, c.end());
        prop_assert_eq!(norm(a.clone()), norm(b));
        for cam in ['a', 'b', 'c'] {
            let solo: Vec<Ev> = c.evs.iter().copied().filter(|e| matches!(e.2, In::Sig { cam: x, .. } | In::Lost { cam: x, .. } if x == cam)).collect();
            let want = norm(run(c.policy(), &solo, None, c.end()));
            let got = norm(a.iter().filter(|r| r.cam == cam).cloned().collect());
            prop_assert_eq!(got, want, "camera {}", cam);
        }
    }
}

/// P7: the generator must reach the branches the properties are about (a property over a branch that
/// never runs proves nothing). Draws the same cases deterministically and counts.
#[test]
fn the_generators_reach_every_branch_the_properties_cover() {
    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;
    let mut runner = TestRunner::deterministic();
    let strat = arb_any(2, false);
    let mut seen = std::collections::BTreeMap::<&str, u32>::new();
    let mut bump = |k: &'static str| *seen.entry(k).or_default() += 1;
    for _ in 0..300 {
        let c = strat.new_tree(&mut runner).unwrap().current();
        let mut e = engine(c.policy());
        let mut out = Vec::new();
        drive(&c.evs, None, None, 0, c.end(), &mut |inp, _| {
            e.step(inp, &mut out);
        });
        for t in &out {
            match (t.change, t.event.end_reason()) {
                (Change::Updated, _) => bump("updated"),
                (Change::Closed, Some(r)) => bump(r.as_str()),
                _ => {}
            }
        }
        let k = e.counters();
        if k.pending_opens > 0 {
            bump("pending");
        }
        if k.coalesced_opens > 0 {
            bump("coalesced");
        }
        if k.latches_set > 0 {
            bump("latch");
        }
    }
    for branch in [
        "updated",
        "stopped",
        "max_duration",
        "source_lost",
        "pending",
        "coalesced",
        "latch",
    ] {
        assert!(
            seen.get(branch).copied().unwrap_or(0) > 0,
            "no generated case reached {branch}: {seen:?}"
        );
    }
}
