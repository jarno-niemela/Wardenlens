//! Adversarial tests for `ProbeKind` and `lowers_userspace_hazard` (#720, ADR 0015 section 4
//! point 3, section 10 and section 11), written against the public API only.

use std::collections::HashSet;

use proptest::prelude::*;
use wardenlens_core::remote::{
    MAX_BACKEND_STATE_LEN, ProbeKind, ProbeOutcome, RemoteState, lowers_userspace_hazard,
};

/// Every non-text probe outcome this crate version has.
const FIXED_OUTCOMES: [ProbeOutcome<'static>; 8] = [
    ProbeOutcome::NotConfigured,
    ProbeOutcome::SocketMissing,
    ProbeOutcome::SocketMissingAtDefault,
    ProbeOutcome::Refused,
    ProbeOutcome::TimedOut,
    ProbeOutcome::Oversize,
    ProbeOutcome::Malformed,
    ProbeOutcome::Failed,
];

/// Kinds are built only by `from_probe` outside core (#727).
fn stopped_kind() -> ProbeKind {
    ProbeKind::from_probe(ProbeOutcome::Backend("Stopped"))
}

fn failed_kind() -> ProbeKind {
    ProbeKind::from_probe(ProbeOutcome::Failed)
}

/// The pre-#720 mapping (main at 618b7a4), written out independently, for the outcomes that
/// existed then. `None` for the outcomes #720 adds.
fn old_mapping(outcome: ProbeOutcome<'_>) -> Option<RemoteState> {
    Some(match outcome {
        ProbeOutcome::NotConfigured => RemoteState::NotConfigured,
        ProbeOutcome::SocketMissing | ProbeOutcome::Refused | ProbeOutcome::TimedOut => {
            RemoteState::Down
        }
        ProbeOutcome::Oversize | ProbeOutcome::Malformed => RemoteState::Unknown,
        ProbeOutcome::Backend(raw) => match raw {
            "Running" => RemoteState::Up,
            "NeedsLogin" | "NeedsMachineAuth" => RemoteState::LoginRequired,
            "Stopped" => RemoteState::Down,
            _ => RemoteState::Unknown,
        },
        _ => return None,
    })
}

/// ADR 0015 section 4 point 3, as an independent oracle: lowered only for a `BackendState`
/// exactly `Stopped` or a socket missing at the default path.
fn hazard_oracle(outcome: ProbeOutcome<'_>) -> bool {
    matches!(
        outcome,
        ProbeOutcome::SocketMissingAtDefault | ProbeOutcome::Backend("Stopped")
    )
}

#[test]
fn hazard_is_lowered_by_exactly_two_fixed_outcomes() {
    let lowered: Vec<_> = FIXED_OUTCOMES
        .into_iter()
        .filter(|o| lowers_userspace_hazard(ProbeKind::from_probe(*o)))
        .collect();
    assert_eq!(lowered, vec![ProbeOutcome::SocketMissingAtDefault]);
}

#[test]
fn hazard_never_lowered_for_the_adr_never_list() {
    // ADR 0015 section 4 point 3 and the section 14 row for #379: a wrong (non-default) path,
    // refused, a timeout, an `unknown` probe; plus `Failed` and `NotConfigured`.
    for o in [
        ProbeOutcome::SocketMissing,
        ProbeOutcome::Refused,
        ProbeOutcome::TimedOut,
        ProbeOutcome::Oversize,
        ProbeOutcome::Malformed,
        ProbeOutcome::Failed,
        ProbeOutcome::NotConfigured,
        ProbeOutcome::Backend(""),
        ProbeOutcome::Backend("Running"),
        ProbeOutcome::Backend("NeedsLogin"),
        ProbeOutcome::Backend("NeedsMachineAuth"),
        ProbeOutcome::Backend("NoState"),
        ProbeOutcome::Backend("Starting"),
    ] {
        assert!(!lowers_userspace_hazard(ProbeKind::from_probe(o)), "{o:?}");
    }
}

#[test]
fn stopped_near_misses_never_lower() {
    let long_stopped = format!("Stopped{}", " ".repeat(MAX_BACKEND_STATE_LEN));
    let padded_to_cap = format!("{:<width$}", "Stopped", width = MAX_BACKEND_STATE_LEN);
    let over_cap = format!("{:<width$}", "Stopped", width = MAX_BACKEND_STATE_LEN + 1);
    for raw in [
        "stopped",
        "STOPPED",
        " Stopped",
        "Stopped ",
        "Stopped\n",
        "Stopped\r\n",
        "Stopped\0",
        "\u{feff}Stopped",
        "Sto\u{200b}pped",
        "Stoppe\u{0301}d",
        "Ｓtopped",
        "\"Stopped\"",
        "Stopped,",
        "Stop",
        "Stoppedd",
        long_stopped.as_str(),
        padded_to_cap.as_str(),
        over_cap.as_str(),
    ] {
        let kind = ProbeKind::from_probe(ProbeOutcome::Backend(raw));
        assert!(matches!(kind, ProbeKind::Other { .. }), "{raw:?}");
        assert!(!lowers_userspace_hazard(kind), "{raw:?}");
        assert_eq!(kind.state(), RemoteState::Unknown, "{raw:?}");
    }
}

#[test]
fn default_path_true_never_comes_from_a_plain_socket_missing() {
    // A `ProbeKind` cannot be constructed outside core (#727); it can be matched with `{ .. }`.
    let plain = ProbeKind::from_probe(ProbeOutcome::SocketMissing);
    let at_default = ProbeKind::from_probe(ProbeOutcome::SocketMissingAtDefault);
    assert!(matches!(plain, ProbeKind::SocketMissing { .. }));
    assert!(matches!(
        at_default,
        ProbeKind::SocketMissingAtDefault { .. }
    ));
    assert_ne!(plain, at_default);
    assert!(!lowers_userspace_hazard(plain));
    // Only the explicit default-path outcome can produce the lowering kind.
    let mut producers = Vec::new();
    for o in FIXED_OUTCOMES {
        if ProbeKind::from_probe(o) == at_default {
            producers.push(o);
        }
    }
    assert_eq!(producers, vec![ProbeOutcome::SocketMissingAtDefault]);
}

#[test]
fn every_pre_720_mapping_row_is_unchanged() {
    let mut outcomes: Vec<ProbeOutcome<'_>> = FIXED_OUTCOMES.to_vec();
    for raw in [
        "Running",
        "NeedsLogin",
        "NeedsMachineAuth",
        "Stopped",
        "",
        "running",
        "NoState",
        "Starting",
        "InUseOtherUser",
    ] {
        outcomes.push(ProbeOutcome::Backend(raw));
    }
    let mut checked = 0;
    for o in outcomes {
        if let Some(want) = old_mapping(o) {
            assert_eq!(RemoteState::from_probe(o), want, "{o:?}");
            assert_eq!(ProbeKind::from_probe(o).state(), want, "{o:?}");
            checked += 1;
        }
    }
    assert_eq!(checked, 6 + 9);
}

#[test]
fn new_outcomes_map_per_adr_section_10() {
    // A missing socket is `down` wherever it is; another failure is `unknown`, never `down`.
    assert_eq!(
        RemoteState::from_probe(ProbeOutcome::SocketMissingAtDefault),
        RemoteState::Down
    );
    assert_eq!(
        RemoteState::from_probe(ProbeOutcome::Failed),
        RemoteState::Unknown
    );
}

#[test]
fn kind_distinguishes_everything_down_merges() {
    // #379 and #380 need these apart; `RemoteState` merges them into `Down`.
    let downs = [
        ProbeOutcome::SocketMissing,
        ProbeOutcome::SocketMissingAtDefault,
        ProbeOutcome::Refused,
        ProbeOutcome::TimedOut,
        ProbeOutcome::Backend("Stopped"),
    ];
    let kinds: HashSet<ProbeKind> = downs.into_iter().map(ProbeKind::from_probe).collect();
    assert_eq!(kinds.len(), downs.len());
    for o in downs {
        assert_eq!(RemoteState::from_probe(o), RemoteState::Down, "{o:?}");
    }
    // And the `unknown` causes stay apart too (Oversize logs its own line, section 10).
    let unknowns = [
        ProbeOutcome::Oversize,
        ProbeOutcome::Malformed,
        ProbeOutcome::Failed,
        ProbeOutcome::Backend("x"),
    ];
    let kinds: HashSet<ProbeKind> = unknowns.into_iter().map(ProbeKind::from_probe).collect();
    assert_eq!(kinds.len(), unknowns.len());
}

#[test]
fn kind_debug_and_outcome_debug_print_no_input() {
    for raw in [
        "tskey-auth-kSECRET",
        "100.101.102.103",
        "owner@example.invalid",
        "Running",
        "Stopped",
        "NeedsLogin",
    ] {
        let o = ProbeOutcome::Backend(raw);
        assert_eq!(format!("{o:?}"), "Backend(..)");
        assert_eq!(format!("{o:#?}"), "Backend(..)");
        let k = ProbeKind::from_probe(o);
        let d = format!("{k:?} {k:#?}");
        // The variant name may coincide with a pass-list word; no other input text may appear.
        for needle in ["SECRET", "100.", "@", "\""] {
            assert!(!d.contains(needle), "{d}");
        }
    }
}

#[test]
fn kind_is_copy_and_owned_beyond_the_borrow() {
    fn owned<T: 'static + Copy + Send + Sync>(t: T) -> T {
        t
    }
    let kind = {
        let body = String::from("Stopped");
        ProbeKind::from_probe(ProbeOutcome::Backend(&body))
    };
    assert_eq!(owned(kind), stopped_kind());
    assert!(lowers_userspace_hazard(kind));
}

#[test]
fn hazard_and_state_are_const_evaluable() {
    // A kind cannot be constructed in a const here (#727; `from_probe` is not `const`): these
    // `const fn` wrappers compile only while
    // `state` and `lowers_userspace_hazard` stay `const fn`.
    const fn state_of(kind: ProbeKind) -> RemoteState {
        kind.state()
    }
    const fn hazard_of(kind: ProbeKind) -> bool {
        lowers_userspace_hazard(kind)
    }
    assert_eq!(state_of(failed_kind()), RemoteState::Unknown);
    assert!(hazard_of(stopped_kind()));
}

#[test]
fn remote_state_from_backend_state_agrees_with_kind() {
    for raw in [
        "Running",
        "NeedsLogin",
        "NeedsMachineAuth",
        "Stopped",
        "",
        "x",
    ] {
        assert_eq!(
            RemoteState::from_backend_state(raw),
            ProbeKind::from_backend_state(raw).state(),
            "{raw:?}"
        );
        assert_eq!(
            ProbeKind::from_backend_state(raw),
            ProbeKind::from_probe(ProbeOutcome::Backend(raw)),
            "{raw:?}"
        );
    }
}

#[test]
fn lowering_kinds_are_never_up_or_unknown() {
    // A lowered severity must only follow a `down` health value: never `up`, `unknown`,
    // `login_required` or `not_configured`.
    for o in FIXED_OUTCOMES.into_iter().chain([
        ProbeOutcome::Backend("Stopped"),
        ProbeOutcome::Backend("Running"),
    ]) {
        let k = ProbeKind::from_probe(o);
        if lowers_userspace_hazard(k) {
            assert_eq!(k.state(), RemoteState::Down, "{o:?}");
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2048))]

    #[test]
    fn hazard_equals_the_oracle_for_any_backend_text(raw in any::<String>()) {
        let o = ProbeOutcome::Backend(&raw);
        prop_assert_eq!(lowers_userspace_hazard(ProbeKind::from_probe(o)), hazard_oracle(o));
        prop_assert_eq!(Some(ProbeKind::from_probe(o).state()), old_mapping(o));
    }

    #[test]
    fn hazard_equals_the_oracle_near_stopped(
        p in ".{0,2}", s in ".{0,2}", flip in prop::collection::vec(any::<bool>(), 7)
    ) {
        let base: String = "Stopped"
            .chars()
            .zip(flip)
            .map(|(c, f)| if f { c.to_ascii_uppercase() } else { c })
            .collect();
        let raw = format!("{p}{base}{s}");
        let o = ProbeOutcome::Backend(&raw);
        prop_assert_eq!(lowers_userspace_hazard(ProbeKind::from_probe(o)), raw == "Stopped");
        let d = format!("{:?}", ProbeKind::from_probe(o));
        prop_assert!(raw == "Stopped" || !d.contains(raw.as_str()), "{}", d);
    }
}
