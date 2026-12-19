//! Adversarial tests of the operating mode and the pure egress policy (#346, ADR 0014 sections 1,
//! 2.2, 4.1, 4.2). The expected values are an independent, hand-written transcription of the ADR's
//! inventory as a character matrix, not the implementation's `ROWS` and never `min_mode()`.

#![expect(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::arithmetic_side_effects,
    reason = "test support helpers of an integration test (clippy.toml allows these only inside #[test] fns)"
)]

use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::pin;
use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};

use proptest::prelude::*;

use wardenlens_core::camera::Host;
use wardenlens_core::config::bind::{BindClass, classify};
use wardenlens_core::mode::{
    ApprovedAddr, Connector, Decision, EgressError, EgressPurpose, EgressRequest, Mode, ModeError,
    decide,
};

use BindClass as C;
use EgressPurpose as P;

/// Class column order of `MATRIX`.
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

/// ADR 0014 2.2 transcribed by hand, one string per purpose, one char per class in `CLASSES`
/// order: `p` privacy, `a` agents, `b` backup, `f` full, `-` no row (denied in every mode).
///                     Lo Pr UL T6 LL Cg Un Pu Re
const MATRIX: [(EgressPurpose, &str); 11] = [
    (P::Camera, "pppp-p-f-"),     // E1 Loopback+LAN+TAILNET, E2 Public full
    (P::Discovery, "-pp------"),  // E3 replies from LAN only
    (P::LocalProbe, "pppp-p-f-"), // E4 not LinkLocal, E4b Public full
    (P::RestreamUpstream, "ppp------"), // E5 Loopback + LAN
    (P::IceServer, "pppp-p-f-"),  // E6, E7
    (P::VendorCloud, "-------f-"), // E8
    (P::Backup, "bbbb-b-b-"),     // E9
    (P::Notify, "ffff-f-f-"),     // E10
    (P::UpdateCheck, "-------f-"), // E11
    (P::RuntimeModelCloud, "aaa----a-"), // E12 Public, E12b Loopback + LAN; no TAILNET
    (P::DoctorUpnp, "-pp-p----"), // E16 LAN or LinkLocal
];

fn cell(purpose: EgressPurpose, class: BindClass) -> Option<Mode> {
    let (_, row) = MATRIX
        .iter()
        .find(|(p, _)| *p == purpose)
        .expect("purpose in matrix");
    let i = CLASSES.iter().position(|c| *c == class).expect("class");
    match row.as_bytes()[i] {
        b'p' => Some(Mode::Privacy),
        b'a' => Some(Mode::Agents),
        b'b' => Some(Mode::Backup),
        b'f' => Some(Mode::Full),
        b'-' => None,
        other => panic!("bad cell {other}"),
    }
}

fn modes() -> [Mode; 4] {
    [Mode::Privacy, Mode::Agents, Mode::Backup, Mode::Full]
}

fn rank(m: Mode) -> u8 {
    match m {
        Mode::Privacy => 0,
        Mode::Agents => 1,
        Mode::Backup => 2,
        Mode::Full => 3,
    }
}

#[test]
fn matrix_names_every_purpose_once() {
    assert_eq!(MATRIX.len(), EgressPurpose::ALL.len());
    for p in EgressPurpose::ALL {
        assert_eq!(MATRIX.iter().filter(|(q, _)| *q == p).count(), 1, "{p}");
    }
    for (_, row) in MATRIX {
        assert_eq!(row.len(), CLASSES.len());
    }
}

#[test]
fn decide_matches_hand_transcribed_adr_matrix_in_every_cell() {
    let mut checked = 0;
    for (purpose, _) in MATRIX {
        for class in CLASSES {
            for mode in modes() {
                let want = match cell(purpose, class) {
                    None => Decision::DenyClass { class },
                    Some(needed) if rank(mode) >= rank(needed) => Decision::Allow,
                    Some(needed) => Decision::DenyMode { needed },
                };
                assert_eq!(
                    decide(mode, purpose, class),
                    want,
                    "{mode} {purpose} {class:?}"
                );
                checked += 1;
            }
        }
    }
    assert_eq!(checked, 11 * 9 * 4);
}

#[test]
fn unspecified_and_refused_are_denied_for_every_purpose_in_every_mode() {
    for purpose in EgressPurpose::ALL {
        for mode in modes() {
            for class in [C::Unspecified, C::Refused] {
                assert_eq!(decide(mode, purpose, class), Decision::DenyClass { class });
            }
        }
    }
}

#[test]
fn link_local_is_reachable_only_by_doctor_upnp() {
    for purpose in EgressPurpose::ALL {
        for mode in modes() {
            let d = decide(mode, purpose, C::LinkLocal);
            if purpose == P::DoctorUpnp {
                assert_eq!(d, Decision::Allow);
            } else {
                assert_eq!(
                    d,
                    Decision::DenyClass {
                        class: C::LinkLocal
                    },
                    "{mode} {purpose}"
                );
            }
        }
    }
}

#[test]
fn no_purpose_allows_public_in_privacy_and_lowest_public_cell_is_agents() {
    let mut lowest = Mode::Full;
    for purpose in EgressPurpose::ALL {
        assert_ne!(decide(Mode::Privacy, purpose, C::Public), Decision::Allow);
        for mode in modes() {
            if decide(mode, purpose, C::Public) == Decision::Allow && mode < lowest {
                lowest = mode;
            }
        }
    }
    assert_eq!(lowest, Mode::Agents);
}

#[test]
fn privacy_allows_no_cloud_purpose_at_any_class() {
    for purpose in [
        P::VendorCloud,
        P::Backup,
        P::Notify,
        P::UpdateCheck,
        P::RuntimeModelCloud,
    ] {
        for class in CLASSES {
            assert_ne!(decide(Mode::Privacy, purpose, class), Decision::Allow);
        }
    }
}

#[test]
fn tailnet_classes_are_treated_alike_except_where_the_adr_excludes_them() {
    // TAILNET = Cgnat + TailnetV6: no row lists one without the other.
    for purpose in EgressPurpose::ALL {
        for mode in modes() {
            let a = decide(mode, purpose, C::Cgnat) == Decision::Allow;
            let b = decide(mode, purpose, C::TailnetV6) == Decision::Allow;
            assert_eq!(a, b, "{mode} {purpose}");
        }
    }
    // LAN = Private + UniqueLocal likewise.
    for purpose in EgressPurpose::ALL {
        for mode in modes() {
            let a = decide(mode, purpose, C::Private) == Decision::Allow;
            let b = decide(mode, purpose, C::UniqueLocal) == Decision::Allow;
            assert_eq!(a, b, "{mode} {purpose}");
        }
    }
}

#[test]
fn allowed_is_monotone_in_mode_and_deny_needed_is_above_mode() {
    for purpose in EgressPurpose::ALL {
        for class in CLASSES {
            for (i, lo) in modes().into_iter().enumerate() {
                for hi in modes().into_iter().skip(i) {
                    if decide(lo, purpose, class) == Decision::Allow {
                        assert_eq!(decide(hi, purpose, class), Decision::Allow);
                    }
                }
                if let Decision::DenyMode { needed } = decide(lo, purpose, class) {
                    assert!(needed > lo);
                    assert_eq!(decide(needed, purpose, class), Decision::Allow);
                }
            }
        }
    }
}

/// ADR 4.2 step 1: refuse before DNS exactly when no row of the purpose allows the current mode.
#[test]
fn check_mode_passes_iff_some_class_is_allowed_in_that_mode() {
    for purpose in EgressPurpose::ALL {
        for mode in modes() {
            let any = CLASSES
                .iter()
                .any(|c| decide(mode, purpose, *c) == Decision::Allow);
            assert_eq!(purpose.check_mode(mode).is_ok(), any, "{mode} {purpose}");
            if let Err(e) = purpose.check_mode(mode) {
                match e {
                    EgressError::Denied {
                        mode: m,
                        purpose: p,
                        needed,
                    } => {
                        assert_eq!((m, p), (mode, purpose));
                        assert!(needed > mode);
                        assert!(purpose.check_mode(needed).is_ok());
                    }
                    other => panic!("unexpected {other:?}"),
                }
            }
        }
    }
}

#[test]
fn into_result_maps_each_decision() {
    for purpose in EgressPurpose::ALL {
        for mode in modes() {
            for class in CLASSES {
                let d = decide(mode, purpose, class);
                let r = d.into_result(mode, purpose);
                match d {
                    Decision::Allow => assert_eq!(r, Ok(())),
                    Decision::DenyMode { needed } => assert_eq!(
                        r,
                        Err(EgressError::Denied {
                            mode,
                            purpose,
                            needed
                        })
                    ),
                    Decision::DenyClass { class: c } => {
                        assert_eq!(c, class);
                        assert_eq!(
                            r,
                            Err(EgressError::DeniedAddress {
                                mode,
                                purpose,
                                class
                            })
                        );
                    }
                }
            }
        }
    }
}

// ---- Mode parse -------------------------------------------------------------------------------

#[test]
fn mode_parse_accepts_exactly_four_names_and_round_trips() {
    for m in modes() {
        assert_eq!(Mode::from_str(&m.to_string()), Ok(m));
        assert_eq!(m.to_string(), m.as_str());
    }
    let names: Vec<String> = modes().iter().map(ToString::to_string).collect();
    assert_eq!(names, ["privacy", "agents", "backup", "full"]);
}

#[test]
fn mode_parse_refuses_near_misses_without_echoing_input() {
    let bad = [
        "",
        " ",
        "Privacy",
        "PRIVACY",
        "pRivacy",
        " privacy",
        "privacy ",
        "privacy\n",
        "privacy\r\n",
        "\tfull",
        "full\0",
        "\0full",
        "fulL",
        "ful",
        "fulll",
        "privacy,full",
        "privacy full",
        "\u{FEFF}privacy",
        "privacy\u{200B}",
        "p\u{0280}ivacy",
        "\u{0440}rivacy", // Cyrillic er
        "b\u{0430}ckup",  // Cyrillic a
        "\u{FF46}ull",    // fullwidth f
        "agent\u{0455}",  // Cyrillic dze
        "full\u{0301}",   // combining acute
        "\u{202E}lluf",   // RTL override
        "Full",
        "FULL",
        "none",
        "default",
        "0",
        "1",
        "3",
        "privacy\u{0}",
        "agents/",
        "\"full\"",
        "'full'",
        "full;",
        "ＦＵＬＬ",
    ];
    let canonical = ModeError::Unknown.to_string();
    for s in bad {
        let e = Mode::from_str(s).expect_err(s);
        assert_eq!(e, ModeError::Unknown);
        let shown = e.to_string();
        assert_eq!(shown, canonical, "message varies with input {s:?}");
        let dbg = format!("{e:?}");
        assert!(
            !dbg.contains(s) || s.is_empty() || canonical.contains(s),
            "{s:?}"
        );
    }
}

proptest! {
    #[test]
    fn mode_parse_accepts_only_the_four_names(s in "\\PC{0,12}") {
        let ok = ["privacy", "agents", "backup", "full"].contains(&s.as_str());
        prop_assert_eq!(Mode::from_str(&s).is_ok(), ok);
    }

    #[test]
    fn mode_parse_refuses_every_single_char_edit_of_a_name(
        idx in 0usize..4,
        pos in 0usize..8,
        ch in any::<char>(),
        op in 0u8..3,
    ) {
        let name = ["privacy", "agents", "backup", "full"][idx];
        let mut chars: Vec<char> = name.chars().collect();
        let p = pos % (chars.len() + 1);
        match op {
            0 => chars.insert(p, ch),
            1 if p < chars.len() => { chars[p] = ch; }
            _ if p < chars.len() => { chars.remove(p); }
            _ => chars.push(ch),
        }
        let s: String = chars.into_iter().collect();
        let ok = ["privacy", "agents", "backup", "full"].contains(&s.as_str());
        prop_assert_eq!(Mode::from_str(&s).is_ok(), ok);
    }
}

#[test]
fn mode_order_is_the_nesting() {
    assert!(Mode::Privacy < Mode::Agents);
    assert!(Mode::Agents < Mode::Backup);
    assert!(Mode::Backup < Mode::Full);
    assert_eq!(Mode::ALL, modes());
}

// ---- SEC-6: no host or address in any rendering -----------------------------------------------

const SYNTH_NAME: &str = "cam-x9q.example.test";
const SYNTH_V4: &str = "192.0.2.77";
const SYNTH_V6: &str = "2001:db8::7a7a";

fn needles(text: &str) -> Vec<String> {
    let mut v = vec![text.to_string(), text.to_ascii_uppercase()];
    if let Ok(ip) = text.parse::<IpAddr>() {
        v.push(ip.to_string());
        if let IpAddr::V4(a) = ip {
            v.push(a.to_ipv6_mapped().to_string());
            v.push(format!("{:?}", a.octets()));
            v.push(u32::from(a).to_string());
        }
        if let IpAddr::V6(a) = ip {
            v.push(format!("{:?}", a.segments()));
        }
    }
    v
}

#[test]
fn egress_request_debug_never_shows_the_host() {
    for text in [SYNTH_NAME, SYNTH_V4, SYNTH_V6] {
        let host = Host::new(text).expect("synthetic host");
        for purpose in EgressPurpose::ALL {
            let req = EgressRequest {
                purpose,
                host: host.clone(),
                port: 45_123,
            };
            let dbg = format!("{req:?} {req:#?}");
            for n in needles(text) {
                assert!(!dbg.contains(&n), "{n} in {dbg}");
            }
        }
    }
}

#[test]
fn approved_addr_debug_never_shows_the_address_or_port() {
    let addrs = [
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 77)), 45_123),
        SocketAddr::new(SYNTH_V6.parse().expect("v6"), 45_123),
        SocketAddr::new(
            IpAddr::V6(Ipv4Addr::new(192, 0, 2, 77).to_ipv6_mapped()),
            45_123,
        ),
    ];
    for addr in addrs {
        let class = classify(addr.ip().to_canonical());
        for purpose in EgressPurpose::ALL {
            let a = ApprovedAddr::new(addr, purpose);
            let dbg = format!("{a:?} {a:#?}");
            for n in needles(&addr.ip().to_string()) {
                assert!(!dbg.contains(&n), "{n} in {dbg}");
            }
            assert!(!dbg.contains("45123"), "port in {dbg}");
            assert_eq!(a.addr(), addr);
            assert_eq!(a.purpose(), purpose);
            assert_eq!(a.class(), class);
        }
    }
}

#[test]
fn every_error_names_mode_and_purpose_and_no_digits_of_an_address() {
    let mut errs = Vec::new();
    for purpose in EgressPurpose::ALL {
        for mode in modes() {
            errs.push(EgressError::Unreachable { mode, purpose });
            for class in CLASSES {
                if let Err(e) = decide(mode, purpose, class).into_result(mode, purpose) {
                    errs.push(e);
                }
            }
        }
    }
    let mut kinds = [false; 3];
    for e in errs {
        let shown = e.to_string();
        let dbg = format!("{e:?}");
        match e {
            EgressError::Denied {
                mode,
                purpose,
                needed,
            } => {
                kinds[0] = true;
                assert!(shown.contains(mode.as_str()) && shown.contains(purpose.as_str()));
                assert!(shown.contains(needed.as_str()));
            }
            EgressError::DeniedAddress { mode, purpose, .. } => {
                kinds[1] = true;
                assert!(shown.contains(mode.as_str()) && shown.contains(purpose.as_str()));
            }
            EgressError::Unreachable { mode, purpose } => {
                kinds[2] = true;
                assert!(shown.contains(mode.as_str()) && shown.contains(purpose.as_str()));
            }
            _ => panic!("unknown variant"),
        }
        // The only digit allowed is the one in the class name `TailnetV6`.
        let shown = shown.replace("TailnetV6", "");
        let dbg = dbg.replace("TailnetV6", "");
        assert!(!shown.chars().any(|c| c.is_ascii_digit()), "{shown}");
        assert!(!dbg.chars().any(|c| c.is_ascii_digit()), "{dbg}");
    }
    assert_eq!(kinds, [true; 3]);
}

// ---- Connector port: a fake through the public API -----------------------------------------

fn block_on<F: Future>(f: F) -> F::Output {
    let mut f = pin!(f);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

/// A fake that follows ADR 4.2 for IP literals: step 1, then classify and decide, then dial.
struct Fake {
    mode: Mode,
    resolves: AtomicUsize,
    dials: AtomicUsize,
}

impl Fake {
    fn vet(&self, req: &EgressRequest) -> Result<ApprovedAddr, EgressError> {
        req.purpose.check_mode(self.mode)?;
        let Ok(ip) = req.host.expose().parse::<IpAddr>() else {
            self.resolves.fetch_add(1, Ordering::SeqCst);
            return Err(EgressError::Unreachable {
                mode: self.mode,
                purpose: req.purpose,
            });
        };
        let class = classify(ip.to_canonical());
        decide(self.mode, req.purpose, class).into_result(self.mode, req.purpose)?;
        Ok(ApprovedAddr::new(
            SocketAddr::new(ip, req.port),
            req.purpose,
        ))
    }
}

impl Connector for Fake {
    type Stream = SocketAddr;

    fn connect(
        &self,
        request: EgressRequest,
    ) -> impl Future<Output = Result<Self::Stream, EgressError>> + Send {
        let r = self.vet(&request).map(|a| {
            self.dials.fetch_add(1, Ordering::SeqCst);
            a.addr()
        });
        async move { r }
    }

    fn approve(
        &self,
        request: EgressRequest,
    ) -> impl Future<Output = Result<ApprovedAddr, EgressError>> + Send {
        let r = self.vet(&request);
        async move { r }
    }
}

/// A generic caller, as a feature crate would be (ADR 0004 section 1: generics, never `dyn`).
fn dial_via<C: Connector + Sync>(
    c: &C,
    req: EgressRequest,
) -> impl Future<Output = Result<C::Stream, EgressError>> + Send + '_ {
    c.connect(req)
}

fn host(t: &str) -> Host {
    Host::new(t).expect("host")
}

#[test]
fn fake_connector_denied_by_mode_never_resolves_or_dials() {
    for purpose in EgressPurpose::ALL {
        for mode in modes() {
            let fake = Fake {
                mode,
                resolves: AtomicUsize::new(0),
                dials: AtomicUsize::new(0),
            };
            let req = EgressRequest {
                purpose,
                host: host(SYNTH_NAME),
                port: 443,
            };
            let r = block_on(dial_via(&fake, req.clone()));
            if mode < purpose.min_mode() {
                assert_eq!(
                    r,
                    Err(EgressError::Denied {
                        mode,
                        purpose,
                        needed: purpose.min_mode()
                    })
                );
                assert_eq!(fake.resolves.load(Ordering::SeqCst), 0);
            }
            assert_eq!(fake.dials.load(Ordering::SeqCst), 0);
            let a = block_on(fake.approve(req));
            assert!(a.is_err());
            assert_eq!(fake.dials.load(Ordering::SeqCst), 0);
        }
    }
}

#[test]
fn fake_connector_denied_by_class_never_dials_and_allowed_dials_once() {
    let addrs: [IpAddr; 8] = [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V4(Ipv4Addr::new(192, 168, 7, 7)),
        IpAddr::V4(Ipv4Addr::new(100, 64, 1, 1)),
        IpAddr::V4(Ipv4Addr::new(169, 254, 3, 3)),
        IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
        IpAddr::V6(Ipv6Addr::new(0xfd7a, 0x115c, 0xa1e0, 0, 0, 0, 0, 1)),
        IpAddr::V6(Ipv6Addr::new(0xfd12, 0, 0, 0, 0, 0, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)),
    ];
    for ip in addrs {
        let class = classify(ip);
        for purpose in EgressPurpose::ALL {
            for mode in modes() {
                let fake = Fake {
                    mode,
                    resolves: AtomicUsize::new(0),
                    dials: AtomicUsize::new(0),
                };
                let req = EgressRequest {
                    purpose,
                    host: host(&ip.to_string()),
                    port: 554,
                };
                let r = block_on(dial_via(&fake, req));
                let allowed = cell(purpose, class).is_some_and(|m| rank(mode) >= rank(m));
                assert_eq!(r.is_ok(), allowed, "{mode} {purpose} {class:?}");
                assert_eq!(
                    fake.dials.load(Ordering::SeqCst),
                    usize::from(allowed),
                    "{mode} {purpose} {class:?}"
                );
            }
        }
    }
}

#[test]
fn ipv4_mapped_addresses_classify_as_their_ipv4_form_for_decide() {
    // ADR 2.1: a mapped address is classed by its IPv4 form, so a mapped public address must not
    // sneak into privacy as some IPv6 class that a local row lists.
    for v4 in [
        Ipv4Addr::new(8, 8, 8, 8),
        Ipv4Addr::new(192, 168, 1, 1),
        Ipv4Addr::new(100, 64, 0, 1),
        Ipv4Addr::new(169, 254, 169, 254),
        Ipv4Addr::LOCALHOST,
    ] {
        let mapped = IpAddr::V6(v4.to_ipv6_mapped());
        assert_eq!(classify(mapped), classify(IpAddr::V4(v4)), "{v4}");
        for purpose in EgressPurpose::ALL {
            for mode in modes() {
                assert_eq!(
                    decide(mode, purpose, classify(mapped)),
                    decide(mode, purpose, classify(IpAddr::V4(v4)))
                );
            }
        }
    }
}
