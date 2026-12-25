//! Adversary tests of the mode change planning and the `ModeStore` port (#348, ADR 0014 section 5).
//! They use the public API only.
#![expect(
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::string_slice,
    clippy::unwrap_used,
    clippy::panic,
    reason = "test code"
)]

use std::collections::BTreeSet;
use std::sync::Mutex;

use proptest::prelude::*;
use wardenlens_core::config::bind::BindClass;
use wardenlens_core::mode::{
    Actor, EgressPurpose, Mode, ModeChange, ModeChangeError, ModeChangeRecord, ModeStore,
    ModeStoreError, effective_or_default, newly_denied, plan_change,
};
use wardenlens_core::time::UnixMs;

/// Lowest first, with the exact confirmation; the index is the rank.
const NAMES: [(Mode, &str); 4] = [
    (Mode::Privacy, "privacy"),
    (Mode::Agents, "agents"),
    (Mode::Backup, "backup"),
    (Mode::Full, "full"),
];

/// The second column of an inventory row of ADR 0014 section 2.2, as a rank.
fn rank(mode: &str) -> Option<usize> {
    let mode = mode.trim().trim_matches('`');
    NAMES.iter().position(|(_, name)| *name == mode)
}

/// The rows of the ADR document that need more than `privacy` and are sockets of Wardenlens:
/// (id, purpose, rank of the needed mode, classes), in document order.
fn adr_rows() -> Vec<(String, String, usize, Vec<&'static str>)> {
    let adr = include_str!("../../../docs/adr/0014-operating-modes-and-provenance.md");
    let mut rows = Vec::new();
    for line in adr.lines().filter(|l| l.starts_with("| E")) {
        let cells: Vec<&str> = line.split('|').map(str::trim).collect();
        let (id, what, mode, peers) = (cells[1], cells[2], cells[3], cells[4]);
        let Some(needed) = rank(mode).filter(|r| *r > 0) else {
            continue;
        };
        if peers == "n/a" {
            continue;
        }
        let peers = peers.split(';').next().unwrap();
        let mut classes = Vec::new();
        for word in peers.split(',') {
            match word.trim() {
                "`Loopback`" => classes.push("Loopback"),
                "LAN" => classes.extend(["Private", "UniqueLocal"]),
                "TAILNET" => classes.extend(["Cgnat", "TailnetV6"]),
                "`Public`" => classes.push("Public"),
                other => panic!("row {id}: unknown peer class {other}"),
            }
        }
        let purpose = what.split('`').nth(1).unwrap();
        rows.push((id.to_owned(), purpose.to_owned(), needed, classes));
    }
    rows
}

#[test]
fn every_transition_lists_what_the_adr_document_says_it_disables() {
    let rows = adr_rows();
    let ids: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(
        ids,
        ["E2", "E4b", "E7", "E8", "E9", "E10", "E11", "E12", "E12b"]
    );
    for (from_rank, (from, _)) in NAMES.into_iter().enumerate() {
        for (to_rank, (to, _)) in NAMES.into_iter().enumerate() {
            let want: Vec<String> = rows
                .iter()
                .filter(|(_, _, needed, _)| from_rank >= *needed && to_rank < *needed)
                .flat_map(|(_, purpose, _, classes)| {
                    classes.iter().map(move |c| format!("{purpose} ({c})"))
                })
                .collect();
            let got: Vec<String> = newly_denied(from, to)
                .iter()
                .map(ToString::to_string)
                .collect();
            assert_eq!(got, want, "{from} to {to}");
        }
    }
}

/// Two steps down disable the same pairs as one step, each once.
#[test]
fn a_lowering_in_steps_disables_the_same_pairs_as_one_lowering() {
    let set = |from, to| -> BTreeSet<String> {
        let pairs = newly_denied(from, to);
        let set: BTreeSet<String> = pairs.iter().map(ToString::to_string).collect();
        assert_eq!(set.len(), pairs.len(), "a pair is listed twice");
        set
    };
    for high in 0..4 {
        for mid in 0..=high {
            for low in 0..=mid {
                let [h, m, l] = [high, mid, low].map(|i| NAMES[i].0);
                let (first, second) = (set(h, m), set(m, l));
                assert!(first.is_disjoint(&second), "{h} {m} {l}");
                let both: BTreeSet<String> = first.union(&second).cloned().collect();
                assert_eq!(both, set(h, l), "{h} {m} {l}");
            }
        }
    }
}

/// For every triple and a set of confirmations: accepted only with the exact name of the requested
/// mode, never above the ceiling, never for the current mode.
#[test]
fn no_triple_is_accepted_with_any_other_confirmation() {
    let mut texts: Vec<String> = vec![String::new(), "\0".into(), "yes".into(), "x".repeat(70_000)];
    for (_, name) in NAMES {
        texts.push(name.into());
        texts.push(name.to_uppercase());
        for i in 0..name.len() {
            texts.push(name[..i].into());
            let flipped = name[i..=i].to_uppercase();
            texts.push(format!("{}{flipped}{}", &name[..i], &name[i + 1..]));
        }
        for pad in [
            " ", "\t", "\n", "\r\n", "\0", "\u{a0}", "\u{301}", "\u{200d}", "\u{202e}", "\u{feff}",
        ] {
            texts.push(format!("{name}{pad}"));
            texts.push(format!("{pad}{name}"));
        }
        texts.push(format!("\"{name}\""));
        texts.push(format!("{name}{name}"));
    }
    let mut accepted = 0;
    for (current, (current_mode, _)) in NAMES.into_iter().enumerate() {
        for (requested, (requested_mode, exact)) in NAMES.into_iter().enumerate() {
            for (ceiling, (ceiling_mode, _)) in NAMES.into_iter().enumerate() {
                for text in &texts {
                    let got = plan_change(current_mode, requested_mode, ceiling_mode, text);
                    let ok = requested <= ceiling && requested != current && text == exact;
                    assert_eq!(got.is_ok(), ok, "{current} {requested} {ceiling} {text:?}");
                    accepted += usize::from(ok);
                }
            }
        }
    }
    // Requested 0 to 3 has 4, 3, 2, 1 ceilings and three other current modes.
    assert_eq!(accepted, 30);
}

/// A store built from the public API only, as the SQLite one (#355) must be. The mutex is its
/// transaction; `None` is a missing `mode_state` row.
#[derive(Default)]
struct OtherStore(Mutex<(Option<Mode>, Vec<ModeChangeRecord>)>);

impl ModeStore for OtherStore {
    fn effective(&self) -> Result<Option<Mode>, ModeStoreError> {
        Ok(self.0.lock().unwrap().0)
    }

    fn apply(&self, record: &ModeChangeRecord) -> Result<(), ModeStoreError> {
        let mut state = self.0.lock().unwrap();
        record.check_from(state.0)?;
        state.0 = Some(record.to);
        state.1.push(record.clone());
        Ok(())
    }

    fn history(&self, limit: usize) -> Result<Vec<ModeChangeRecord>, ModeStoreError> {
        let state = self.0.lock().unwrap();
        Ok(state.1.iter().rev().take(limit).cloned().collect())
    }
}

fn record(change: ModeChange, at: i64) -> ModeChangeRecord {
    change.into_record(
        UnixMs::new(1_700_000_000_000_i64 + at).unwrap(),
        Actor::Cli { uid: u32::MAX },
    )
}

/// Whatever is planned, on however old a reading, the audit is one unbroken chain from `privacy`,
/// the mode is the end of it, and every row lists what its own step disabled.
fn run_and_check<S: ModeStore>(store: &S, steps: &[(usize, usize, bool)]) -> usize {
    let mut old = effective_or_default(store).unwrap();
    let mut stale = 0;
    for (at, &(requested, ceiling, reread)) in (0_i64..).zip(steps) {
        let before = effective_or_default(store).unwrap();
        if reread {
            old = before;
        }
        let (requested, name) = NAMES[requested];
        let Ok(change) = plan_change(old, requested, NAMES[ceiling].0, name) else {
            continue;
        };
        let result = store.apply(&record(change, at));
        if old == before {
            assert_eq!(result, Ok(()));
            assert_eq!(store.effective(), Ok(Some(requested)));
        } else {
            stale += 1;
            assert_eq!(result, Err(ModeStoreError::Stale));
            assert_eq!(effective_or_default(store), Ok(before));
        }
    }
    let mut mode = Mode::Privacy;
    for row in store.history(usize::MAX).unwrap().iter().rev() {
        assert_eq!(row.from, mode, "the audit chain is broken");
        assert_ne!(row.from, row.to);
        assert_eq!(row.disabled, newly_denied(row.from, row.to));
        mode = row.to;
    }
    assert_eq!(effective_or_default(store), Ok(mode));
    stale
}

proptest! {
    #[test]
    fn any_sequence_of_fresh_and_outdated_changes_keeps_mode_and_audit_in_step(
        steps in prop::collection::vec((0..4_usize, 0..4_usize, any::<bool>()), 0..60)
    ) {
        run_and_check(&OtherStore::default(), &steps);
        #[cfg(feature = "test-support")]
        run_and_check(&wardenlens_core::mode::MemoryModeStore::default(), &steps);
    }
}

#[test]
fn the_sequence_check_reaches_the_stale_branch() {
    // privacy to agents; then privacy to full planned on the first reading.
    let steps = [(1, 3, true), (3, 3, false)];
    assert_eq!(run_and_check(&OtherStore::default(), &steps), 1);
}

/// Of many callers that planned on the same reading exactly one wins; the others write nothing.
#[cfg(feature = "test-support")]
#[test]
fn of_concurrent_changes_planned_on_one_reading_exactly_one_is_stored() {
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicU32, Ordering};

    let store = wardenlens_core::mode::MemoryModeStore::default();
    let (barrier, stored) = (Barrier::new(9), AtomicU32::new(0));
    std::thread::scope(|scope| {
        for i in 0..9_usize {
            let (store, barrier, stored) = (store.clone(), &barrier, &stored);
            scope.spawn(move || {
                let (to, name) = NAMES[1 + i % 3];
                let change = plan_change(Mode::Privacy, to, Mode::Full, name).unwrap();
                barrier.wait();
                match store.apply(&record(change, 0)) {
                    Ok(()) => drop(stored.fetch_add(1, Ordering::SeqCst)),
                    Err(error) => assert_eq!(error, ModeStoreError::Stale),
                }
            });
        }
    });
    assert_eq!(stored.load(Ordering::SeqCst), 1);
    let rows = store.history(10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(store.effective(), Ok(Some(rows[0].to)));
}

/// A missing row counts as `privacy` only: a change planned on a higher mode is never stored in
/// its place, and a present row is never taken for the default.
#[test]
fn check_from_accepts_only_the_stored_mode_or_the_default_of_a_missing_row() {
    for (from, _) in NAMES {
        let row = ModeChangeRecord {
            at: UnixMs::new(1_700_000_000_000).unwrap(),
            from,
            to: Mode::Agents,
            actor: Actor::ConfigCeiling,
            disabled: Vec::new(),
        };
        assert_eq!(row.check_from(None).is_ok(), from == Mode::Privacy);
        for (stored, _) in NAMES {
            assert_eq!(row.check_from(Some(stored)).is_ok(), stored == from);
        }
    }
}

/// The operator reads the lowest ceiling that would admit the request, and it does.
#[test]
fn the_needed_ceiling_of_a_refusal_is_the_lowest_that_admits_it() {
    for (current, _) in NAMES {
        for (requested, name) in NAMES {
            for (ceiling, _) in NAMES {
                let got = plan_change(current, requested, ceiling, name);
                let Err(ModeChangeError::AboveCeiling { needed }) = got else {
                    continue;
                };
                for (other, _) in NAMES {
                    let refused = matches!(
                        plan_change(current, requested, other, name),
                        Err(ModeChangeError::AboveCeiling { .. })
                    );
                    assert_eq!(refused, other < needed, "{current} {requested} {other}");
                }
            }
        }
    }
}

/// `disabled` never names what the lower mode still allows on the LAN.
#[test]
fn a_lowering_to_privacy_keeps_every_local_camera() {
    for class in [
        BindClass::Loopback,
        BindClass::Private,
        BindClass::UniqueLocal,
        BindClass::Cgnat,
        BindClass::TailnetV6,
    ] {
        assert!(
            !newly_denied(Mode::Full, Mode::Privacy)
                .iter()
                .any(|p| p.purpose == EgressPurpose::Camera && p.class == class)
        );
    }
}
