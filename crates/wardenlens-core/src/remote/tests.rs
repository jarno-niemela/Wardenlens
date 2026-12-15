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
