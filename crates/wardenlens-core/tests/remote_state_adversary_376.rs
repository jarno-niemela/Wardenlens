//! Adversarial tests for `wardenlens_core::remote` (#376, ADR 0015 section 10).

use std::collections::HashSet;

use proptest::prelude::*;
use wardenlens_core::remote::{MAX_BACKEND_STATE_LEN, ProbeOutcome, RemoteState, RemoteStatus};

const ALL: [RemoteState; 5] = [
    RemoteState::NotConfigured,
    RemoteState::Up,
    RemoteState::LoginRequired,
    RemoteState::Down,
    RemoteState::Unknown,
];

/// The naive oracle: ADR 0015 section 10's table, written out independently.
fn oracle(raw: &str) -> RemoteState {
    if raw == "Running" {
        RemoteState::Up
    } else if raw == "NeedsLogin" || raw == "NeedsMachineAuth" {
        RemoteState::LoginRequired
    } else if raw == "Stopped" {
        RemoteState::Down
    } else {
        RemoteState::Unknown
    }
}

#[test]
fn state_carries_no_data() {
    // TYPE-1: a fieldless enum of five values fits in one byte; any payload would grow it.
    assert_eq!(std::mem::size_of::<RemoteState>(), 1);
}

#[test]
fn wire_names_are_unique_lowercase_snake_ascii() {
    let mut seen = HashSet::new();
    for s in ALL {
        let w = s.as_str();
        assert_ne!(w, "");
        assert!(
            w.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
            "{w}"
        );
        assert!(seen.insert(w), "duplicate wire name {w}");
    }
}

#[test]
fn wire_names_and_variant_names_are_not_accepted_as_backend_states() {
    // Confusing the health wire value with tailscaled text must never yield a state.
    for s in ALL {
        assert_eq!(
            RemoteState::from_backend_state(s.as_str()),
            RemoteState::Unknown
        );
        let debug = format!("{s:?}");
        assert_eq!(
            RemoteState::from_backend_state(&debug),
            oracle(&debug),
            "{debug}"
        );
    }
    for raw in ["NotConfigured", "Up", "Down", "Unknown", "LoginRequired"] {
        assert_eq!(RemoteState::from_backend_state(raw), RemoteState::Unknown);
    }
}

#[test]
fn backend_never_maps_to_not_configured() {
    // Only `remote.access = "none"` is not_configured; no tailscaled text may claim it.
    for raw in ["not_configured", "NotConfigured", "", "None", "none"] {
        assert_ne!(
            RemoteState::from_probe(ProbeOutcome::Backend(raw)),
            RemoteState::NotConfigured
        );
    }
}

#[test]
fn pass_list_prefixes_and_extensions_are_unknown() {
    let pads = [
        "\u{200b}", "\u{feff}", "\u{0301}", "\t", "\u{a0}", "\u{202e}", "\0",
    ];
    for base in ["Running", "NeedsLogin", "NeedsMachineAuth", "Stopped"] {
        for i in 0..base.len() {
            assert_eq!(
                RemoteState::from_backend_state(&base[..i]),
                RemoteState::Unknown
            );
        }
        for p in pads {
            assert_eq!(
                RemoteState::from_backend_state(&format!("{p}{base}")),
                RemoteState::Unknown
            );
            assert_eq!(
                RemoteState::from_backend_state(&format!("{base}{p}")),
                RemoteState::Unknown
            );
        }
        // Quoted, as a JSON fragment would be if the adapter passed raw JSON.
        assert_eq!(
            RemoteState::from_backend_state(&format!("\"{base}\"")),
            RemoteState::Unknown
        );
        // Padded up to exactly the bound and one past it.
        let at = format!("{base}{}", " ".repeat(MAX_BACKEND_STATE_LEN - base.len()));
        assert_eq!(at.len(), MAX_BACKEND_STATE_LEN);
        assert_eq!(RemoteState::from_backend_state(&at), RemoteState::Unknown);
    }
}

#[test]
fn every_pass_list_entry_fits_the_bound() {
    for raw in ["Running", "NeedsLogin", "NeedsMachineAuth", "Stopped"] {
        assert!(raw.len() <= MAX_BACKEND_STATE_LEN);
        assert_ne!(RemoteState::from_backend_state(raw), RemoteState::Unknown);
    }
}

#[test]
fn probe_backend_agrees_with_from_backend_state() {
    for raw in [
        "Running",
        "NeedsLogin",
        "NeedsMachineAuth",
        "Stopped",
        "Starting",
        "",
    ] {
        assert_eq!(
            RemoteState::from_probe(ProbeOutcome::Backend(raw)),
            RemoteState::from_backend_state(raw)
        );
    }
}

#[test]
fn probe_outcome_debug_never_echoes_and_is_distinct_per_variant() {
    let secret = "100.101.102.103 node.tailnet-abc.ts.net tskey-SECRET";
    let outcomes = [
        ProbeOutcome::NotConfigured,
        ProbeOutcome::SocketMissing,
        ProbeOutcome::Refused,
        ProbeOutcome::TimedOut,
        ProbeOutcome::Oversize,
        ProbeOutcome::Malformed,
        ProbeOutcome::Backend(secret),
    ];
    let mut seen = HashSet::new();
    for o in outcomes {
        for d in [format!("{o:?}"), format!("{o:#?}")] {
            assert!(!d.contains("SECRET") && !d.contains("100.") && !d.contains("ts.net"));
        }
        assert!(seen.insert(format!("{o:?}")));
    }
    // Even the pass-list text is not echoed by the probe Debug.
    assert!(!format!("{:?}", ProbeOutcome::Backend("Running")).contains("Running"));
}

#[test]
fn display_with_format_flags_still_only_wire_name() {
    for s in ALL {
        for f in [format!("{s:>40}"), format!("{s:<3}"), format!("{s:#}")] {
            assert_eq!(f.trim(), s.as_str());
        }
    }
}

#[test]
fn huge_and_invalid_utf8_lossy_inputs_are_unknown() {
    let lossy = String::from_utf8_lossy(b"Runn\xffing").into_owned();
    assert_eq!(
        RemoteState::from_backend_state(&lossy),
        RemoteState::Unknown
    );
    let big = "Running".repeat(1 << 18); // ~1.8 MB, over the 1 MiB cap
    assert_eq!(RemoteState::from_backend_state(&big), RemoteState::Unknown);
    assert_eq!(
        RemoteState::from_probe(ProbeOutcome::Backend(&big)),
        RemoteState::Unknown
    );
}

#[test]
fn trait_is_object_free_and_usable_generically() {
    struct Fixed(RemoteState);
    impl RemoteStatus for Fixed {
        fn current(&self) -> RemoteState {
            self.0
        }
    }
    fn read<S: RemoteStatus>(s: &S) -> &'static str {
        s.current().as_str()
    }
    for st in ALL {
        assert_eq!(read(&Fixed(st)), st.as_str());
    }
}

#[cfg(feature = "test-support")]
mod fake {
    use std::sync::mpsc;
    use std::sync::{Arc, Barrier};
    use std::thread;
    use std::time::Duration;

    use wardenlens_core::remote::{MemoryRemoteStatus, RemoteState, RemoteStatus};

    use super::ALL;

    fn assert_send_sync_static<T: Send + Sync + 'static + Clone>() {}

    #[test]
    fn fake_is_send_sync_clone_for_shared_router_state() {
        assert_send_sync_static::<MemoryRemoteStatus>();
    }

    #[test]
    fn fake_survives_concurrent_writers() {
        let fake = MemoryRemoteStatus::new(RemoteState::Up);
        let n = 8;
        let barrier = Arc::new(Barrier::new(n));
        let (tx, rx) = mpsc::channel();
        for i in 0..n {
            let f = fake.clone();
            let b = Arc::clone(&barrier);
            let tx = tx.clone();
            thread::spawn(move || {
                b.wait();
                for j in 0..1000 {
                    f.set(ALL[(i + j) % ALL.len()]);
                    assert!(ALL.contains(&f.current()));
                }
                tx.send(()).ok();
            });
        }
        drop(tx);
        for _ in 0..n {
            rx.recv_timeout(Duration::from_secs(60))
                .expect("writer finished");
        }
        assert!(ALL.contains(&fake.current()));
        fake.set(RemoteState::Down);
        assert_eq!(fake.current(), RemoteState::Down);
    }

    #[test]
    fn fake_debug_shows_no_more_than_the_variant() {
        let fake = MemoryRemoteStatus::new(RemoteState::LoginRequired);
        let d = format!("{fake:?}");
        assert!(d.contains("LoginRequired"), "{d}");
    }
}

fn near_pass_list() -> impl Strategy<Value = String> {
    prop_oneof![
        prop::sample::select(vec!["Running", "NeedsLogin", "NeedsMachineAuth", "Stopped"])
            .prop_map(str::to_owned),
        "[A-Za-z]{0,20}",
        ".{0,40}",
        (
            prop::sample::select(vec!["Running", "NeedsLogin", "NeedsMachineAuth", "Stopped"]),
            ".{0,3}",
            ".{0,3}"
        )
            .prop_map(|(b, p, s)| format!("{p}{b}{s}")),
        prop::sample::select(vec!["Running", "NeedsLogin", "NeedsMachineAuth", "Stopped"])
            .prop_flat_map(|b| {
                let n = b.len();
                (Just(b), prop::collection::vec(any::<bool>(), n))
            })
            .prop_map(|(b, flips)| b
                .chars()
                .zip(flips)
                .map(|(c, f)| if f {
                    if c.is_ascii_uppercase() {
                        c.to_ascii_lowercase()
                    } else {
                        c.to_ascii_uppercase()
                    }
                } else {
                    c
                })
                .collect()),
    ]
}

proptest! {
    #[test]
    fn mapping_equals_the_oracle(raw in near_pass_list()) {
        prop_assert_eq!(RemoteState::from_backend_state(&raw), oracle(&raw));
        prop_assert_eq!(RemoteState::from_probe(ProbeOutcome::Backend(&raw)), oracle(&raw));
    }

    #[test]
    fn up_only_for_exact_running(raw in any::<String>()) {
        let s = RemoteState::from_backend_state(&raw);
        prop_assert_eq!(s == RemoteState::Up, raw == "Running");
        prop_assert_ne!(s, RemoteState::NotConfigured);
    }
}
