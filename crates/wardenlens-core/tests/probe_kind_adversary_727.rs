//! Adversarial tests for #727: `ProbeKind` comes only from `ProbeKind::from_probe` outside core,
//! and severity goes only through `lowers_userspace_hazard` and `state()` (ADR 0015 section 4
//! point 6). Public API only.

use wardenlens_core::remote::{
    DEFAULT_TAILSCALED_SOCKET, ProbeKind, ProbeOutcome, RemoteState, lowers_userspace_hazard,
};

// The two forge attempts (a `{ default_path, .. }` write on a plain and on a default-path
// `SocketMissing`) are `compile_fail` doc-tests on `ProbeKind` now: no field exists to reach.

/// Other crates cannot construct a kind but can match every variant with a `{ .. }` pattern (ADR
/// 0015 section 4 point 6: a review rule, not a compiler guarantee). This pins the exact variant
/// each outcome maps to.
#[test]
fn from_probe_maps_each_outcome_to_its_exact_variant() {
    let k = ProbeKind::from_probe;
    assert!(matches!(
        k(ProbeOutcome::NotConfigured),
        ProbeKind::NotConfigured { .. }
    ));
    assert!(matches!(
        k(ProbeOutcome::SocketMissing),
        ProbeKind::SocketMissing { .. }
    ));
    assert!(matches!(
        k(ProbeOutcome::SocketMissingAtDefault),
        ProbeKind::SocketMissingAtDefault { .. }
    ));
    assert!(matches!(
        k(ProbeOutcome::Refused),
        ProbeKind::Refused { .. }
    ));
    assert!(matches!(
        k(ProbeOutcome::TimedOut),
        ProbeKind::TimedOut { .. }
    ));
    assert!(matches!(
        k(ProbeOutcome::Oversize),
        ProbeKind::Oversize { .. }
    ));
    assert!(matches!(
        k(ProbeOutcome::Malformed),
        ProbeKind::Malformed { .. }
    ));
    assert!(matches!(k(ProbeOutcome::Failed), ProbeKind::Failed { .. }));
    assert!(matches!(
        k(ProbeOutcome::Backend("Running")),
        ProbeKind::Running { .. }
    ));
    for raw in ["NeedsLogin", "NeedsMachineAuth"] {
        assert!(matches!(
            k(ProbeOutcome::Backend(raw)),
            ProbeKind::LoginRequired { .. }
        ));
    }
    assert!(matches!(
        k(ProbeOutcome::Backend("Stopped")),
        ProbeKind::Stopped { .. }
    ));
    for raw in ["", "Nope", "stopped", "Stopped ", "NoState"] {
        assert!(
            matches!(k(ProbeOutcome::Backend(raw)), ProbeKind::Other { .. }),
            "{raw:?}"
        );
    }
}

/// Every kind with an exact variant agrees with `state()` and the hazard rule (an oracle written
/// with patterns, independent of `from_probe`).
#[test]
fn hazard_and_state_agree_with_a_pattern_oracle() {
    let outcomes = [
        ProbeOutcome::NotConfigured,
        ProbeOutcome::SocketMissing,
        ProbeOutcome::SocketMissingAtDefault,
        ProbeOutcome::Refused,
        ProbeOutcome::TimedOut,
        ProbeOutcome::Oversize,
        ProbeOutcome::Malformed,
        ProbeOutcome::Failed,
        ProbeOutcome::Backend("Running"),
        ProbeOutcome::Backend("NeedsLogin"),
        ProbeOutcome::Backend("Stopped"),
        ProbeOutcome::Backend("x"),
    ];
    for o in outcomes {
        let kind = ProbeKind::from_probe(o);
        let lowers = matches!(
            kind,
            ProbeKind::Stopped { .. } | ProbeKind::SocketMissingAtDefault { .. }
        );
        assert_eq!(lowers_userspace_hazard(kind), lowers, "{o:?}");
        assert_eq!(kind.state(), RemoteState::from_probe(o), "{o:?}");
    }
}

/// ADR 0015 section 4 point 6 and section 6: the constant equals the config default and is a
/// path the config validator accepts (absolute, lexically canonical, no trailing slash).
#[test]
fn default_socket_constant_is_absolute_and_lexically_canonical() {
    assert_eq!(
        DEFAULT_TAILSCALED_SOCKET,
        "/var/run/tailscale/tailscaled.sock"
    );
    let rest = DEFAULT_TAILSCALED_SOCKET
        .strip_prefix('/')
        .expect("absolute");
    assert_ne!(rest, "");
    for c in rest.split('/') {
        assert!(!c.is_empty() && c != "." && c != "..", "{c:?}");
    }
    assert!(DEFAULT_TAILSCALED_SOCKET.is_ascii());
}
