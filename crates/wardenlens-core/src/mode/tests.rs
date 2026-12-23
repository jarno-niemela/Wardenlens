//! Tests of the mode, the egress policy and the connector port (ADR 0014 sections 1, 2.2, 4.1).
//!
//! The expected values are a literal copy of the ADR's inventory (`ROWS`), never `min_mode()` or
//! `decide` themselves (TEST-8, TEST-9).

use std::future::Future;
use std::net::IpAddr;
use std::pin::pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};

use proptest::prelude::*;

use super::*;
use crate::camera::Host;
use crate::config::bind::classify;

use BindClass as C;
use EgressPurpose as P;
use Mode as M;

fn block_on<F: Future>(f: F) -> F::Output {
    let mut f = pin!(f);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

fn is_send<T: Send>(t: T) -> T {
    t
}

/// Every class. `class_index` has no wildcard arm, so a new `BindClass` stops this file compiling
/// until the table below names it.
const CLASSES: [BindClass; 9] = [
    C::Loopback,
    C::Private,
    C::UniqueLocal,
    C::TailnetV6,
    C::LinkLocal,
    C::Cgnat,
    C::Unspecified,
    C::Public,
    C::Refused,
];

const fn class_index(c: BindClass) -> usize {
    match c {
        C::Loopback => 0,
        C::Private => 1,
        C::UniqueLocal => 2,
        C::TailnetV6 => 3,
        C::LinkLocal => 4,
        C::Cgnat => 5,
        C::Unspecified => 6,
        C::Public => 7,
        C::Refused => 8,
    }
}

const LOCAL: &[BindClass] = &[
    C::Loopback,
    C::Private,
    C::UniqueLocal,
    C::Cgnat,
    C::TailnetV6,
];
const LOCAL_PUBLIC: &[BindClass] = &[
    C::Loopback,
    C::Private,
    C::UniqueLocal,
    C::Cgnat,
    C::TailnetV6,
    C::Public,
];

/// ADR 0014 section 2.2, one entry per row: (row id, purpose, minimum mode, allowed peer classes).
/// LAN = `Private` + `UniqueLocal`; TAILNET = `Cgnat` + `TailnetV6`.
const ROWS: &[(&str, EgressPurpose, Mode, &[BindClass])] = &[
    ("E1", P::Camera, M::Privacy, LOCAL),
    ("E2", P::Camera, M::Full, &[C::Public]),
    (
        "E3",
        P::Discovery,
        M::Privacy,
        &[C::Private, C::UniqueLocal],
    ),
    ("E4", P::LocalProbe, M::Privacy, LOCAL),
    ("E4b", P::LocalProbe, M::Full, &[C::Public]),
    (
        "E5",
        P::RestreamUpstream,
        M::Privacy,
        &[C::Loopback, C::Private, C::UniqueLocal],
    ),
    ("E6", P::IceServer, M::Privacy, LOCAL),
    ("E7", P::IceServer, M::Full, &[C::Public]),
    ("E8", P::VendorCloud, M::Full, &[C::Public]),
    ("E9", P::Backup, M::Backup, LOCAL_PUBLIC),
    ("E10", P::Notify, M::Full, LOCAL_PUBLIC),
    ("E11", P::UpdateCheck, M::Full, &[C::Public]),
    ("E12", P::RuntimeModelCloud, M::Agents, &[C::Public]),
    (
        "E12b",
        P::RuntimeModelCloud,
        M::Agents,
        &[C::Loopback, C::Private, C::UniqueLocal],
    ),
    (
        "E16",
        P::DoctorUpnp,
        M::Privacy,
        &[C::Private, C::UniqueLocal, C::LinkLocal],
    ),
];

/// The expected verdict, read straight from `ROWS`.
fn expected(mode: Mode, purpose: EgressPurpose, class: BindClass) -> Decision {
    let row = ROWS
        .iter()
        .find(|(_, p, _, classes)| *p == purpose && classes.contains(&class));
    match row {
        None => Decision::DenyClass { class },
        Some((_, _, needed, _)) if mode >= *needed => Decision::Allow,
        Some((_, _, needed, _)) => Decision::DenyMode { needed: *needed },
    }
}

#[test]
fn class_list_is_complete_and_in_index_order() {
    for (i, c) in CLASSES.iter().enumerate() {
        assert_eq!(class_index(*c), i);
    }
}

#[test]
fn every_purpose_has_a_row_and_every_row_a_purpose() {
    for p in EgressPurpose::ALL {
        assert!(ROWS.iter().any(|(_, rp, _, _)| *rp == p), "{p} has no row");
    }
    for (id, p, _, _) in ROWS {
        assert!(EgressPurpose::ALL.contains(p), "{id}");
    }
    assert_eq!(EgressPurpose::ALL.len(), 11);
}

#[test]
fn purpose_ids_match_the_adr_and_are_unique() {
    let ids = [
        (P::Camera, "camera"),
        (P::Discovery, "discovery"),
        (P::LocalProbe, "local_probe"),
        (P::RestreamUpstream, "restream_upstream"),
        (P::IceServer, "ice_server"),
        (P::VendorCloud, "vendor_cloud"),
        (P::Backup, "backup"),
        (P::Notify, "notify"),
        (P::UpdateCheck, "update_check"),
        (P::RuntimeModelCloud, "runtime_model_cloud"),
        (P::DoctorUpnp, "doctor_upnp"),
    ];
    assert_eq!(ids.len(), EgressPurpose::ALL.len());
    for (p, id) in ids {
        assert_eq!(p.as_str(), id);
        assert_eq!(p.to_string(), id);
    }
}

/// One row per (mode, purpose): whether the purpose reaches a peer of its first row's class in the
/// mode, as the ADR lists it. Columns: privacy, agents, backup, full.
#[test]
fn mode_by_purpose_table_matches_the_adr() {
    let table: [(EgressPurpose, BindClass, [bool; 4]); 11] = [
        (P::Camera, C::Private, [true, true, true, true]),
        (P::Discovery, C::Private, [true, true, true, true]),
        (P::LocalProbe, C::Loopback, [true, true, true, true]),
        (P::RestreamUpstream, C::Private, [true, true, true, true]),
        (P::IceServer, C::Private, [true, true, true, true]),
        (P::VendorCloud, C::Public, [false, false, false, true]),
        (P::Backup, C::Private, [false, false, true, true]),
        (P::Notify, C::Private, [false, false, false, true]),
        (P::UpdateCheck, C::Public, [false, false, false, true]),
        (P::RuntimeModelCloud, C::Public, [false, true, true, true]),
        (P::DoctorUpnp, C::Private, [true, true, true, true]),
    ];
    for (purpose, class, allowed) in table {
        for (mode, want) in M::ALL.into_iter().zip(allowed) {
            assert_eq!(
                decide(mode, purpose, class) == Decision::Allow,
                want,
                "{mode} {purpose}"
            );
        }
    }
}

#[test]
fn public_peers_of_the_two_row_purposes_need_full() {
    for p in [P::Camera, P::LocalProbe, P::IceServer] {
        for (mode, want) in M::ALL.into_iter().zip([false, false, false, true]) {
            assert_eq!(
                decide(mode, p, C::Public) == Decision::Allow,
                want,
                "{mode} {p}"
            );
        }
        assert_eq!(
            decide(M::Backup, p, C::Public),
            Decision::DenyMode { needed: M::Full }
        );
    }
}

#[test]
fn min_mode_is_the_lowest_row_of_the_purpose_in_the_adr() {
    for p in EgressPurpose::ALL {
        let lowest = ROWS
            .iter()
            .filter(|(_, rp, _, _)| *rp == p)
            .map(|(_, _, m, _)| *m)
            .min();
        assert_eq!(Some(p.min_mode()), lowest, "{p}");
    }
}

#[test]
fn decide_matches_the_adr_for_every_mode_purpose_and_class() {
    let mut allowed = 0;
    let mut deny_mode = 0;
    let mut deny_class = 0;
    for mode in M::ALL {
        for purpose in EgressPurpose::ALL {
            for class in CLASSES {
                let got = decide(mode, purpose, class);
                assert_eq!(
                    got,
                    expected(mode, purpose, class),
                    "{mode} {purpose} {class:?}"
                );
                match got {
                    Decision::Allow => allowed += 1,
                    Decision::DenyMode { .. } => deny_mode += 1,
                    Decision::DenyClass { .. } => deny_class += 1,
                }
            }
        }
    }
    // The generator reaches every arm (P7).
    assert_eq!(allowed + deny_mode + deny_class, 4 * 11 * 9);
    assert!(allowed > 0 && deny_mode > 0 && deny_class > 0);
}

#[test]
fn link_local_unspecified_and_refused_are_denied_in_every_mode_except_the_upnp_gateway() {
    for mode in M::ALL {
        for p in EgressPurpose::ALL {
            for class in [C::LinkLocal, C::Unspecified, C::Refused] {
                let upnp_gateway = p == P::DoctorUpnp && class == C::LinkLocal;
                assert_eq!(
                    decide(mode, p, class) == Decision::Allow,
                    upnp_gateway,
                    "{mode} {p} {class:?}"
                );
            }
        }
    }
}

#[test]
fn tailnet_camera_is_allowed_in_privacy_and_public_camera_only_in_full() {
    for class in [C::Cgnat, C::TailnetV6] {
        assert_eq!(decide(M::Privacy, P::Camera, class), Decision::Allow);
    }
    assert_eq!(
        decide(M::Backup, P::Camera, C::Public),
        Decision::DenyMode { needed: M::Full }
    );
    assert_eq!(decide(M::Full, P::Camera, C::Public), Decision::Allow);
}

#[test]
fn nesting_allowed_in_a_mode_means_allowed_in_every_higher_mode() {
    for purpose in EgressPurpose::ALL {
        for class in CLASSES {
            for (i, low) in M::ALL.into_iter().enumerate() {
                if decide(low, purpose, class) == Decision::Allow {
                    for high in M::ALL.into_iter().skip(i) {
                        assert_eq!(
                            decide(high, purpose, class),
                            Decision::Allow,
                            "{purpose} {class:?}: {low} allows, {high} does not"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn a_deny_names_a_mode_that_would_allow_and_is_above_the_current_one() {
    for mode in M::ALL {
        for purpose in EgressPurpose::ALL {
            for class in CLASSES {
                if let Decision::DenyMode { needed } = decide(mode, purpose, class) {
                    assert!(needed > mode);
                    assert_eq!(decide(needed, purpose, class), Decision::Allow);
                }
            }
        }
    }
}

#[test]
fn check_mode_refuses_below_min_mode_and_names_mode_and_purpose() {
    for p in EgressPurpose::ALL {
        for mode in M::ALL {
            let want = if mode >= p.min_mode() {
                Ok(())
            } else {
                Err(EgressError::Denied {
                    mode,
                    purpose: p,
                    needed: p.min_mode(),
                })
            };
            assert_eq!(p.check_mode(mode), want, "{mode} {p}");
        }
    }
}

#[test]
fn into_result_maps_each_decision() {
    for needed in [M::Agents, M::Backup, M::Full] {
        assert_eq!(
            Decision::DenyMode { needed }.into_result(M::Privacy, P::Backup),
            Err(EgressError::Denied {
                mode: M::Privacy,
                purpose: P::Backup,
                needed
            })
        );
    }
    for class in CLASSES {
        assert_eq!(
            Decision::DenyClass { class }.into_result(M::Agents, P::Notify),
            Err(EgressError::DeniedAddress {
                mode: M::Agents,
                purpose: P::Notify,
                class
            })
        );
    }
    assert_eq!(Decision::Allow.into_result(M::Full, P::Camera), Ok(()));
    assert_eq!(
        Decision::DenyMode { needed: M::Full }.into_result(M::Privacy, P::Notify),
        Err(EgressError::Denied {
            mode: M::Privacy,
            purpose: P::Notify,
            needed: M::Full
        })
    );
    assert_eq!(
        Decision::DenyClass { class: C::Refused }.into_result(M::Full, P::Camera),
        Err(EgressError::DeniedAddress {
            mode: M::Full,
            purpose: P::Camera,
            class: C::Refused
        })
    );
}

// ---- Mode ----

#[test]
fn modes_are_ordered_privacy_to_full() {
    assert!(M::Privacy < M::Agents && M::Agents < M::Backup && M::Backup < M::Full);
    let mut sorted = M::ALL;
    sorted.sort();
    assert_eq!(sorted, M::ALL);
}

#[test]
fn mode_parse_accepts_exactly_the_four_names_and_display_round_trips() {
    for (text, mode) in [
        ("privacy", M::Privacy),
        ("agents", M::Agents),
        ("backup", M::Backup),
        ("full", M::Full),
    ] {
        assert_eq!(text.parse::<Mode>(), Ok(mode));
        assert_eq!(mode.to_string(), text);
        assert_eq!(mode.to_string().parse::<Mode>(), Ok(mode));
    }
}

const FIXED: &str = "operating mode must be exactly one of: privacy, agents, backup, full Unknown";

#[test]
fn mode_parse_refuses_variants_and_look_alikes_without_echoing_them() {
    let bad = [
        "",
        " ",
        "Privacy",
        "PRIVACY",
        "pRivacy",
        "Full",
        "FULL",
        " privacy",
        "privacy ",
        "\tfull",
        "full\n",
        "privacy\0",
        "agent",
        "agentss",
        "none",
        "all",
        "0",
        "priv",
        "\u{430}gents",    // Cyrillic a
        "f\u{3bf}ll",      // Greek omicron
        "\u{ff46}ull",     // fullwidth f
        "pri\u{ad}vacy",   // soft hyphen
        "pri\u{200b}vacy", // zero width space
        "back\u{fb01}up",  // ligature
        "\u{feff}full",    // BOM
        "ba\u{43a}up",
    ];
    for text in bad {
        let err = text.parse::<Mode>().expect_err(text);
        assert_eq!(err, ModeError::Unknown, "{text:?}");
        // The error is one fixed value: nothing of the input can be in it.
        assert_eq!(format!("{err} {err:?}"), FIXED, "{text:?}");
    }
}

proptest! {
    #[test]
    fn mode_parse_refuses_every_other_string_and_never_echoes_it(s in "\\PC{1,12}") {
        prop_assume!(!["privacy", "agents", "backup", "full"].contains(&s.as_str()));
        let err = s.parse::<Mode>().unwrap_err();
        prop_assert_eq!(format!("{err} {err:?}"), FIXED);
    }

    #[test]
    fn a_mode_name_with_one_hostile_char_around_it_is_refused(
        name in prop::sample::select(vec!["privacy", "agents", "backup", "full"]),
        c in any::<char>(),
        front in any::<bool>(),
    ) {
        let s = if front { format!("{c}{name}") } else { format!("{name}{c}") };
        prop_assert!(s.parse::<Mode>().is_err());
    }
}

// ---- Connector ----

/// An in-memory connector: classifies an IP-literal host, applies the policy and counts dials.
struct Fake {
    mode: Mode,
    dials: AtomicUsize,
}

struct FakeStream;

impl Fake {
    const fn new(mode: Mode) -> Self {
        Self {
            mode,
            dials: AtomicUsize::new(0),
        }
    }

    fn vet(&self, request: &EgressRequest) -> Result<ApprovedAddr, EgressError> {
        // Step 1 of ADR 0014 4.2, before any address is looked at.
        request.purpose.check_mode(self.mode)?;
        let unreachable = EgressError::Unreachable {
            mode: self.mode,
            purpose: request.purpose,
        };
        // Fake-only behaviour: the real adapter resolves a name; this fake takes IP literals only
        // and answers `Unreachable` for anything else, though `decide` never ran for that host.
        let ip: IpAddr = request.host.expose().parse().map_err(|_| unreachable)?;
        let class = classify(ip.to_canonical());
        decide(self.mode, request.purpose, class).into_result(self.mode, request.purpose)?;
        Ok(ApprovedAddr::new(
            (ip, request.port).into(),
            request.purpose,
        ))
    }
}

impl Connector for Fake {
    type Stream = FakeStream;

    fn connect(
        &self,
        request: EgressRequest,
    ) -> impl Future<Output = Result<FakeStream, EgressError>> + Send {
        let vetted = self.vet(&request);
        async move {
            vetted?;
            self.dials.fetch_add(1, Ordering::SeqCst);
            Ok(FakeStream)
        }
    }

    fn approve(
        &self,
        request: EgressRequest,
    ) -> impl Future<Output = Result<ApprovedAddr, EgressError>> + Send {
        let vetted = self.vet(&request);
        async move { vetted }
    }
}

fn request(purpose: EgressPurpose, host: &str, port: u16) -> EgressRequest {
    EgressRequest {
        purpose,
        host: Host::new(host).unwrap(),
        port,
    }
}

#[test]
fn a_denied_connect_returns_denied_with_needed_and_never_dials() {
    let fake = Fake::new(M::Privacy);
    let got = block_on(is_send(fake.connect(request(
        P::VendorCloud,
        "198.51.100.7",
        443,
    ))));
    assert_eq!(
        got.err(),
        Some(EgressError::Denied {
            mode: M::Privacy,
            purpose: P::VendorCloud,
            needed: M::Full
        })
    );
    assert_eq!(fake.dials.load(Ordering::SeqCst), 0);
}

#[test]
fn a_public_camera_in_a_lower_mode_is_denied_with_needed_full_and_never_dials() {
    for mode in [M::Privacy, M::Agents, M::Backup] {
        let fake = Fake::new(mode);
        let got = block_on(is_send(fake.connect(request(
            P::Camera,
            "93.184.216.34",
            554,
        ))));
        assert_eq!(
            got.err(),
            Some(EgressError::Denied {
                mode,
                purpose: P::Camera,
                needed: M::Full
            })
        );
        assert_eq!(fake.dials.load(Ordering::SeqCst), 0, "{mode}");
    }
}

#[test]
fn a_denied_address_class_returns_denied_address_and_never_dials() {
    let fake = Fake::new(M::Full);
    let got = block_on(fake.connect(request(P::Camera, "169.254.1.1", 554)));
    assert_eq!(
        got.err(),
        Some(EgressError::DeniedAddress {
            mode: M::Full,
            purpose: P::Camera,
            class: C::LinkLocal
        })
    );
    assert_eq!(fake.dials.load(Ordering::SeqCst), 0);
}

#[test]
fn an_allowed_connect_dials_once_and_approve_returns_the_vetted_address() {
    let fake = Fake::new(M::Privacy);
    assert!(block_on(fake.connect(request(P::Camera, "192.0.2.1", 554))).is_err()); // documentation: Refused
    assert_eq!(fake.dials.load(Ordering::SeqCst), 0);
    assert!(block_on(fake.connect(request(P::Camera, "10.0.0.5", 554))).is_ok());
    assert_eq!(fake.dials.load(Ordering::SeqCst), 1);
    let lease = block_on(is_send(fake.approve(request(P::Camera, "10.0.0.5", 8554)))).unwrap();
    assert_eq!(lease.addr(), "10.0.0.5:8554".parse().unwrap());
    assert_eq!((lease.purpose(), lease.class()), (P::Camera, C::Private));
    assert_eq!(
        fake.dials.load(Ordering::SeqCst),
        1,
        "approve does not dial"
    );
}

#[test]
fn a_denied_approve_returns_denied() {
    let fake = Fake::new(M::Agents);
    let got = block_on(fake.approve(request(P::Notify, "10.0.0.5", 443)));
    assert_eq!(
        got.err(),
        Some(EgressError::Denied {
            mode: M::Agents,
            purpose: P::Notify,
            needed: M::Full
        })
    );
}

#[test]
fn an_unclassifiable_host_is_unreachable_not_denied() {
    let fake = Fake::new(M::Full);
    let got = block_on(fake.connect(request(P::Camera, "cam.example.invalid", 554)));
    assert_eq!(
        got.err(),
        Some(EgressError::Unreachable {
            mode: M::Full,
            purpose: P::Camera
        })
    );
}

#[test]
fn errors_and_leases_name_mode_and_purpose_and_never_a_host_or_address() {
    let host = "nvr-secret.example.invalid";
    let ip = "198.51.100.77";
    let req = request(P::Camera, host, 554);
    assert!(!format!("{req:?}").contains("nvr-secret"));
    assert!(!format!("{req:?} {req:#?}").contains("554"));
    let errors = [
        EgressError::Denied {
            mode: M::Privacy,
            purpose: P::VendorCloud,
            needed: M::Full,
        },
        EgressError::DeniedAddress {
            mode: M::Agents,
            purpose: P::Camera,
            class: C::LinkLocal,
        },
        EgressError::Unreachable {
            mode: M::Full,
            purpose: P::Notify,
        },
    ];
    let want = [
        "egress for purpose vendor_cloud is denied in mode privacy: it needs mode full",
        "egress for purpose camera in mode agents is denied: no row allows an address of class LinkLocal",
        "egress for purpose notify in mode full was allowed but the connection failed",
    ];
    for (e, w) in errors.into_iter().zip(want) {
        assert_eq!(e.to_string(), w);
        assert!(!format!("{e} {e:?}").contains(host));
    }
    let lease = ApprovedAddr::new((ip.parse::<IpAddr>().unwrap(), 554).into(), P::Camera);
    assert!(!format!("{lease:?}").contains(ip));
    assert!(!format!("{lease:?}").contains("554"));
}

// ---- ApprovedAddr derives its own class ----

#[test]
fn a_lease_derives_its_class_from_the_canonical_address_and_cannot_misstate_it() {
    let cases: [(&str, BindClass); 10] = [
        ("127.0.0.1", C::Loopback),
        ("11.0.0.1", C::Public),
        ("192.0.2.1", C::Refused),
        ("10.1.2.3", C::Private),
        ("169.254.169.254", C::LinkLocal),
        ("100.64.0.9", C::Cgnat),
        ("fd00::1", C::UniqueLocal),
        // IPv4-mapped: classified by its IPv4 form, not as an opaque IPv6 address.
        ("::ffff:10.1.2.3", C::Private),
        ("::ffff:169.254.169.254", C::LinkLocal),
        ("::ffff:11.0.0.1", C::Public),
    ];
    for (text, class) in cases {
        let addr = (text.parse::<IpAddr>().unwrap(), 554).into();
        for purpose in P::ALL {
            let lease = ApprovedAddr::new(addr, purpose);
            assert_eq!(lease.class(), class, "{text}");
            assert_eq!(lease.purpose(), purpose);
            assert_eq!(lease.addr(), addr);
        }
    }
}

// ---- Rows with no variant ----

#[test]
fn inventory_rows_without_a_variant_map_to_no_purpose() {
    // E13 dns is a step of another purpose, E14 and E15 are not sockets of Wardenlens (ADR 0014 2.2).
    let rows_without_variant = ["dns", "cloud_agent_ops", "tailscaled"];
    for purpose in P::ALL {
        assert!(
            !rows_without_variant.contains(&purpose.as_str()),
            "{purpose} would give a no-variant row a purpose"
        );
    }
}

#[test]
fn a_refused_request_is_a_denial_and_a_failed_connection_is_not() {
    let (mode, purpose) = (Mode::Privacy, EgressPurpose::Camera);
    let table = [
        (
            EgressError::Denied {
                mode,
                purpose,
                needed: Mode::Full,
            },
            true,
        ),
        (
            EgressError::DeniedAddress {
                mode,
                purpose,
                class: BindClass::Public,
            },
            true,
        ),
        (EgressError::DeniedMetadata { mode, purpose }, true),
        (EgressError::DatagramOnly { mode, purpose }, true),
        (EgressError::TooManyAnswers { mode, purpose }, true),
        (EgressError::NoAnswers { mode, purpose }, false),
        (EgressError::ResolveFailed { mode, purpose }, false),
        (EgressError::ResolveTimedOut { mode, purpose }, false),
        (EgressError::Unreachable { mode, purpose }, false),
    ];
    for (e, denial) in table {
        assert_eq!(e.is_denial(), denial, "{e}");
    }
}
