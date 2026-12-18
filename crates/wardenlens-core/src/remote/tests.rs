use super::*;

const ALL: [RemoteState; 5] = [
    RemoteState::NotConfigured,
    RemoteState::Up,
    RemoteState::LoginRequired,
    RemoteState::Down,
    RemoteState::Unknown,
];

#[test]
fn wire_names_are_a_literal_table() {
    let table = [
        (RemoteState::NotConfigured, "not_configured"),
        (RemoteState::Up, "up"),
        (RemoteState::LoginRequired, "login_required"),
        (RemoteState::Down, "down"),
        (RemoteState::Unknown, "unknown"),
    ];
    for (state, wire) in table {
        assert_eq!(state.as_str(), wire);
        assert_eq!(state.to_string(), wire);
    }
}

#[test]
fn debug_and_display_are_names_only() {
    for s in ALL {
        let debug = format!("{s:?}");
        assert!(!debug.contains('"') && !debug.contains('('), "{debug}");
        assert_eq!(format!("{s}"), s.as_str());
    }
}

#[test]
fn backend_state_table() {
    let long = "R".repeat(MAX_BACKEND_STATE_LEN + 1);
    let huge = "Running".repeat(100_000);
    let exact_len_junk = "x".repeat(MAX_BACKEND_STATE_LEN);
    let rows: Vec<(&str, RemoteState)> = vec![
        ("Running", RemoteState::Up),
        ("NeedsLogin", RemoteState::LoginRequired),
        ("NeedsMachineAuth", RemoteState::LoginRequired),
        ("Stopped", RemoteState::Down),
        ("Starting", RemoteState::Unknown),
        ("NoState", RemoteState::Unknown),
        ("InUseOtherUser", RemoteState::Unknown),
        ("", RemoteState::Unknown),
        ("running", RemoteState::Unknown),
        ("RUNNING", RemoteState::Unknown),
        ("needslogin", RemoteState::Unknown),
        ("NEEDSMACHINEAUTH", RemoteState::Unknown),
        ("stopped", RemoteState::Unknown),
        (" Running", RemoteState::Unknown),
        ("Running ", RemoteState::Unknown),
        ("Running\n", RemoteState::Unknown),
        ("Running\0", RemoteState::Unknown),
        ("Stopped\r\n", RemoteState::Unknown),
        ("Runnіng", RemoteState::Unknown),  // Cyrillic i
        ("Ｒunning", RemoteState::Unknown), // fullwidth R
        ("😀", RemoteState::Unknown),
        (&long, RemoteState::Unknown),
        (&huge, RemoteState::Unknown),
        (&exact_len_junk, RemoteState::Unknown),
    ];
    for (raw, want) in rows {
        assert_eq!(RemoteState::from_backend_state(raw), want, "{raw:?}");
    }
}

#[test]
fn bound_rejects_over_long_before_matching() {
    let at = "a".repeat(MAX_BACKEND_STATE_LEN);
    let over = "a".repeat(MAX_BACKEND_STATE_LEN + 1);
    assert_eq!(bound_backend_state(&at), Some(at.as_str()));
    assert_eq!(bound_backend_state(&over), None);
    // Bytes, not chars: 17 two-byte chars are over the bound.
    assert_eq!(bound_backend_state(&"é".repeat(17)), None);
    assert!(NEEDS_MACHINE_AUTH.len() <= MAX_BACKEND_STATE_LEN);
}

#[test]
fn probe_outcome_table() {
    let rows = [
        (ProbeOutcome::NotConfigured, RemoteState::NotConfigured),
        (ProbeOutcome::SocketMissing, RemoteState::Down),
        (ProbeOutcome::Refused, RemoteState::Down),
        (ProbeOutcome::TimedOut, RemoteState::Down),
        (ProbeOutcome::Oversize, RemoteState::Unknown),
        (ProbeOutcome::Malformed, RemoteState::Unknown),
        (ProbeOutcome::Backend("Running"), RemoteState::Up),
        (
            ProbeOutcome::Backend("NeedsLogin"),
            RemoteState::LoginRequired,
        ),
        (
            ProbeOutcome::Backend("NeedsMachineAuth"),
            RemoteState::LoginRequired,
        ),
        (ProbeOutcome::Backend("Stopped"), RemoteState::Down),
        (ProbeOutcome::Backend("running"), RemoteState::Unknown),
        (ProbeOutcome::Backend(""), RemoteState::Unknown),
    ];
    for (outcome, want) in rows {
        assert_eq!(RemoteState::from_probe(outcome), want, "{outcome:?}");
    }
}

#[test]
fn input_text_is_never_echoed() {
    let secret = "tskey-auth-SECRET100.example.ts.net";
    let outcome = ProbeOutcome::Backend(secret);
    assert!(!format!("{outcome:?}").contains("SECRET"));
    let state = RemoteState::from_probe(outcome);
    assert_eq!(state, RemoteState::Unknown);
    assert!(!format!("{state:?}{state}").contains("SECRET"));
    let long = format!("{secret}{}", "z".repeat(1000));
    let state = RemoteState::from_backend_state(&long);
    assert!(!format!("{state:?}{state}").contains("SECRET"));
}

#[test]
fn memory_fake_reports_and_changes_state() {
    let fake = MemoryRemoteStatus::default();
    assert_eq!(fake.current(), RemoteState::Unknown);
    let other = fake.clone();
    for s in ALL {
        other.set(s);
        assert_eq!(fake.current(), s);
    }
    assert_eq!(
        MemoryRemoteStatus::new(RemoteState::Up).current(),
        RemoteState::Up
    );
}

/// The one list of every `ProbeKind`. The macro builds `KINDS` and, from the same list, an
/// exhaustive `match` with no wildcard: adding a variant to `ProbeKind` fails to compile here
/// until it is listed (E0004), so `KINDS` cannot silently miss one and its length is the
/// match's (TEST-9). A duplicate fails as an unreachable pattern under `-D warnings` and in
/// [`kinds_are_distinct`].
macro_rules! every_kind {
    ($($kind:path),+ $(,)?) => {
        const KINDS: [ProbeKind; [$($kind),+].len()] = [$($kind),+];

        /// Never called for its result; it exists to be an exhaustive match.
        #[expect(dead_code, reason = "exists only so the match must be exhaustive")]
        const fn is_listed(kind: ProbeKind) -> bool {
            match kind {
                $($kind => true,)+
            }
        }
    };
}

every_kind!(
    ProbeKind::NotConfigured,
    ProbeKind::SocketMissing,
    ProbeKind::SocketMissingAtDefault,
    ProbeKind::Refused,
    ProbeKind::TimedOut,
    ProbeKind::Oversize,
    ProbeKind::Malformed,
    ProbeKind::Failed,
    ProbeKind::Running,
    ProbeKind::LoginRequired,
    ProbeKind::Stopped,
    ProbeKind::Other,
);

#[test]
fn kinds_are_distinct() {
    for (i, a) in KINDS.iter().enumerate() {
        for b in &KINDS[i + 1..] {
            assert_ne!(a, b);
        }
    }
}

#[test]
fn lowers_userspace_hazard_table_over_every_kind() {
    for kind in KINDS {
        let want = matches!(kind, ProbeKind::Stopped | ProbeKind::SocketMissingAtDefault);
        assert_eq!(lowers_userspace_hazard(kind), want, "{kind:?}");
    }
    assert!(!lowers_userspace_hazard(ProbeKind::Refused));
    assert!(!lowers_userspace_hazard(ProbeKind::TimedOut));
    assert!(!lowers_userspace_hazard(ProbeKind::Failed));
    assert!(!lowers_userspace_hazard(ProbeKind::SocketMissing));
}

#[test]
fn probe_kind_from_probe_table() {
    let rows = [
        (ProbeOutcome::NotConfigured, ProbeKind::NotConfigured),
        (ProbeOutcome::SocketMissing, ProbeKind::SocketMissing),
        (
            ProbeOutcome::SocketMissingAtDefault,
            ProbeKind::SocketMissingAtDefault,
        ),
        (ProbeOutcome::Refused, ProbeKind::Refused),
        (ProbeOutcome::TimedOut, ProbeKind::TimedOut),
        (ProbeOutcome::Oversize, ProbeKind::Oversize),
        (ProbeOutcome::Malformed, ProbeKind::Malformed),
        (ProbeOutcome::Failed, ProbeKind::Failed),
        (ProbeOutcome::Backend("Running"), ProbeKind::Running),
        (
            ProbeOutcome::Backend("NeedsLogin"),
            ProbeKind::LoginRequired,
        ),
        (
            ProbeOutcome::Backend("NeedsMachineAuth"),
            ProbeKind::LoginRequired,
        ),
        (ProbeOutcome::Backend("Stopped"), ProbeKind::Stopped),
        (ProbeOutcome::Backend("stopped"), ProbeKind::Other),
        (ProbeOutcome::Backend("STOPPED"), ProbeKind::Other),
        (ProbeOutcome::Backend("Stopped "), ProbeKind::Other),
        (ProbeOutcome::Backend(""), ProbeKind::Other),
    ];
    for (outcome, want) in rows {
        assert_eq!(ProbeKind::from_probe(outcome), want, "{outcome:?}");
    }
}

#[test]
fn failed_is_unknown_and_never_down() {
    assert_eq!(
        RemoteState::from_probe(ProbeOutcome::Failed),
        RemoteState::Unknown
    );
    assert_eq!(ProbeKind::Failed.state(), RemoteState::Unknown);
}

#[test]
fn kind_state_table_keeps_every_existing_row() {
    let rows = [
        (ProbeKind::NotConfigured, RemoteState::NotConfigured),
        (ProbeKind::SocketMissingAtDefault, RemoteState::Down),
        (ProbeKind::SocketMissing, RemoteState::Down),
        (ProbeKind::Refused, RemoteState::Down),
        (ProbeKind::TimedOut, RemoteState::Down),
        (ProbeKind::Oversize, RemoteState::Unknown),
        (ProbeKind::Malformed, RemoteState::Unknown),
        (ProbeKind::Failed, RemoteState::Unknown),
        (ProbeKind::Running, RemoteState::Up),
        (ProbeKind::LoginRequired, RemoteState::LoginRequired),
        (ProbeKind::Stopped, RemoteState::Down),
        (ProbeKind::Other, RemoteState::Unknown),
    ];
    assert_eq!(rows.len(), KINDS.len());
    for (kind, want) in rows {
        assert_eq!(kind.state(), want, "{kind:?}");
    }
}

#[test]
fn kind_is_text_free() {
    // TYPE-1: a small Copy value with no heap or borrowed field.
    assert!(std::mem::size_of::<ProbeKind>() <= 2);
    let secret = "tskey-auth-SECRET100.example.ts.net";
    let kind = ProbeKind::from_probe(ProbeOutcome::Backend(secret));
    assert_eq!(kind, ProbeKind::Other);
    assert!(!format!("{kind:?}").contains("SECRET"));
    for k in KINDS {
        let d = format!("{k:?}");
        assert!(!d.contains('"'), "{d}");
    }
}

#[test]
fn probe_outcome_debug_covers_new_variants() {
    assert_eq!(format!("{:?}", ProbeOutcome::Failed), "Failed");
    assert_eq!(
        format!("{:?}", ProbeOutcome::SocketMissingAtDefault),
        "SocketMissingAtDefault"
    );
}
