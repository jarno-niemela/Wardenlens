//! Tests of `plan_change` (#348). Every expected value is a literal written from ADR 0014
//! sections 2.2 and 5; nothing here calls `decide`, `min_mode` or `Ord` to compute one (TEST-8).

use proptest::prelude::*;

use super::*;
use EgressPurpose as P;
use Mode as M;

const PRIVACY_TO_FULL: [Mode; 4] = [M::Privacy, M::Agents, M::Backup, M::Full];

/// Outcomes with a correct confirmation, one grid per ceiling (privacy, agents, backup, full).
/// Row = current, column = requested, both in the order privacy, agents, backup, full.
/// `=` no change, `^` above the ceiling, `+` raise, `-` lowering.
const OUTCOMES: [[&str; 4]; 4] = [
    ["=^^^", "-^^^", "-^^^", "-^^^"],
    ["=+^^", "-=^^", "--^^", "--^^"],
    ["=++^", "-=+^", "--=^", "---^"],
    ["=+++", "-=++", "--=+", "---="],
];

const FULL_ONLY_BEFORE_BACKUP: &[&str] = &[
    "camera (Public)",
    "local_probe (Public)",
    "ice_server (Public)",
    "vendor_cloud (Public)",
];
const BACKUP: &[&str] = &[
    "backup (Loopback)",
    "backup (Private)",
    "backup (UniqueLocal)",
    "backup (Cgnat)",
    "backup (TailnetV6)",
    "backup (Public)",
];
const FULL_ONLY_AFTER_BACKUP: &[&str] = &[
    "notify (Loopback)",
    "notify (Private)",
    "notify (UniqueLocal)",
    "notify (Cgnat)",
    "notify (TailnetV6)",
    "notify (Public)",
    "update_check (Public)",
];
const MODEL: &[&str] = &[
    "runtime_model_cloud (Public)",
    "runtime_model_cloud (Loopback)",
    "runtime_model_cloud (Private)",
    "runtime_model_cloud (UniqueLocal)",
];

/// Every lowering with what it disables, in the order of the ADR's table: E2, E4b, E7, E8, E9,
/// E10, E11, E12, E12b.
fn lowerings() -> [(Mode, Mode, Vec<&'static str>); 6] {
    let (before, after) = (FULL_ONLY_BEFORE_BACKUP, FULL_ONLY_AFTER_BACKUP);
    [
        (M::Full, M::Backup, [before, after].concat()),
        (M::Full, M::Agents, [before, BACKUP, after].concat()),
        (M::Full, M::Privacy, [before, BACKUP, after, MODEL].concat()),
        (M::Backup, M::Agents, BACKUP.to_vec()),
        (M::Backup, M::Privacy, [BACKUP, MODEL].concat()),
        (M::Agents, M::Privacy, MODEL.to_vec()),
    ]
}

fn names(pairs: &[EgressPair]) -> Vec<String> {
    pairs.iter().map(ToString::to_string).collect()
}

const fn name(mode: Mode) -> &'static str {
    match mode {
        M::Privacy => "privacy",
        M::Agents => "agents",
        M::Backup => "backup",
        M::Full => "full",
    }
}

#[test]
fn every_current_requested_ceiling_triple_has_the_adr_outcome() {
    let mut seen = 0;
    for (ceiling, grid) in PRIVACY_TO_FULL.into_iter().zip(OUTCOMES) {
        for (current, row) in PRIVACY_TO_FULL.into_iter().zip(grid) {
            assert_eq!(row.len(), 4);
            for (requested, want) in PRIVACY_TO_FULL.into_iter().zip(row.chars()) {
                let label = format!("{current} to {requested}, ceiling {ceiling}");
                let got = plan_change(current, requested, ceiling, name(requested));
                match want {
                    '=' => assert_eq!(got, Err(ModeChangeError::NoChange), "{label}"),
                    '^' => assert_eq!(
                        got,
                        Err(ModeChangeError::AboveCeiling { needed: requested }),
                        "{label}"
                    ),
                    _ => {
                        let change = got.expect(&label);
                        assert_eq!((change.from, change.to), (current, requested), "{label}");
                        assert_eq!(change.disabled.is_empty(), want == '+', "{label}");
                    }
                }
                seen += 1;
            }
        }
    }
    assert_eq!(seen, 64);
}

#[test]
fn a_lowering_lists_exactly_the_newly_denied_pairs_in_table_order() {
    for (from, to, want) in lowerings() {
        let change = plan_change(from, to, M::Full, name(to)).unwrap();
        assert_eq!(names(&change.disabled), want, "{from} to {to}");
        assert_eq!(newly_denied(from, to), change.disabled, "{from} to {to}");
    }
}

#[test]
fn a_raise_or_no_change_disables_nothing() {
    for (i, from) in PRIVACY_TO_FULL.into_iter().enumerate() {
        for to in PRIVACY_TO_FULL.into_iter().skip(i) {
            assert_eq!(newly_denied(from, to), [], "{from} to {to}");
        }
    }
}

/// `ROWS` lists each allowed pair once: a pair that `decide` allows and `ROWS` lacks would be
/// missing from every disabled list.
#[test]
fn the_rows_hold_every_pair_that_full_allows_exactly_once() {
    let classes = [
        BindClass::Loopback,
        BindClass::Private,
        BindClass::UniqueLocal,
        BindClass::TailnetV6,
        BindClass::LinkLocal,
        BindClass::Cgnat,
        BindClass::Unspecified,
        BindClass::Public,
        BindClass::Refused,
    ];
    for purpose in P::ALL {
        for class in classes {
            let listed = ROWS
                .iter()
                .filter(|(p, listed)| *p == purpose && listed.contains(&class))
                .count();
            let allowed = decide(M::Full, purpose, class) == Decision::Allow;
            assert_eq!(listed, usize::from(allowed), "{purpose} ({class:?})");
        }
    }
}

#[test]
fn a_confirmation_that_is_not_the_exact_name_is_refused() {
    let table = [
        ("missing", ""),
        ("wrong case", "Agents"),
        ("upper case", "AGENTS"),
        ("trailing space", "agents "),
        ("leading space", " agents"),
        ("trailing newline", "agents\n"),
        ("trailing NUL", "agents\0"),
        ("prefix", "agent"),
        ("longer", "agentss"),
        ("the current mode", "privacy"),
        ("a higher mode", "full"),
        ("Cyrillic a", "\u{430}gents"),
        ("fullwidth a", "\u{ff41}gents"),
        ("zero width space", "agents\u{200b}"),
        ("yes", "yes"),
    ];
    for (what, text) in table {
        assert_eq!(
            plan_change(M::Privacy, M::Agents, M::Full, text),
            Err(ModeChangeError::ConfirmationMismatch),
            "{what}"
        );
    }
}

#[test]
fn a_lowering_needs_the_confirmation_too() {
    for text in ["", "full", "Privacy"] {
        assert_eq!(
            plan_change(M::Full, M::Privacy, M::Full, text),
            Err(ModeChangeError::ConfirmationMismatch)
        );
    }
}

/// A wrong confirmation never hides the other refusals.
#[test]
fn the_ceiling_and_the_same_mode_are_judged_before_the_confirmation() {
    assert_eq!(
        plan_change(M::Privacy, M::Full, M::Backup, "wrong"),
        Err(ModeChangeError::AboveCeiling { needed: M::Full })
    );
    assert_eq!(
        plan_change(M::Agents, M::Agents, M::Full, "wrong"),
        Err(ModeChangeError::NoChange)
    );
}

#[test]
fn each_refusal_has_its_message() {
    let table = [
        (
            ModeChangeError::AboveCeiling { needed: M::Backup },
            "mode backup is above the ceiling: mode.max must be at least backup",
        ),
        (
            ModeChangeError::NoChange,
            "the requested mode is already the current mode",
        ),
        (
            ModeChangeError::ConfirmationMismatch,
            "the confirmation must be exactly the name of the requested mode",
        ),
    ];
    for (error, want) in table {
        assert_eq!(error.to_string(), want);
    }
}

proptest! {
    #[test]
    fn a_mode_name_with_one_more_character_is_refused(c in any::<char>(), front in any::<bool>()) {
        let text = if front { format!("{c}backup") } else { format!("backup{c}") };
        prop_assert_eq!(
            plan_change(M::Privacy, M::Backup, M::Full, &text),
            Err(ModeChangeError::ConfirmationMismatch)
        );
    }
}
