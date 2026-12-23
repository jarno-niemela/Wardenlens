//! What `TokioConnector` allows, in which order, and what it connects to (#349, ADR 0014 4.2).
//! The expected values are a hand-written copy of the inventory of ADR 0014 2.2.

#![expect(
    clippy::panic,
    reason = "test support helpers of an integration test (clippy.toml allows this only inside #[test] fns)"
)]

mod common;

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use common::{BlackHole, FakeResolver, Listener, NAME, Script, connector, refusing, request};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::Instant;
use wardenlens_core::camera::CameraId;
use wardenlens_core::config::bind::BindClass;
use wardenlens_core::mode::{Connector, EgressError, EgressPurpose, Mode};
use wardenlens_egress::REQUEST_TIMEOUT;

use BindClass as C;
use EgressPurpose as P;

/// One address of each class, with the class.
const SAMPLES: [(&str, BindClass); 9] = [
    ("127.0.0.1", C::Loopback),
    ("10.1.2.3", C::Private),
    ("fd12:3456::1", C::UniqueLocal),
    ("fd7a:115c:a1e0::5", C::TailnetV6),
    ("169.254.7.7", C::LinkLocal),
    ("100.64.0.9", C::Cgnat),
    ("0.0.0.0", C::Unspecified),
    ("8.8.8.8", C::Public),
    ("192.0.2.10", C::Refused),
];

/// The purposes that may connect: the lowest mode with a row, then per sample the lowest mode
/// that admits it (`p`rivacy, `a`gents, `b`ackup, `f`ull, `-` never).
const ROWS: [(EgressPurpose, Mode, &str); 9] = [
    (P::Camera, Mode::Privacy, "pppp-p-f-"),
    (P::LocalProbe, Mode::Privacy, "pppp-p-f-"),
    (P::RestreamUpstream, Mode::Privacy, "ppp------"),
    (P::IceServer, Mode::Privacy, "pppp-p-f-"),
    (P::VendorCloud, Mode::Full, "-------f-"),
    (P::Backup, Mode::Backup, "bbbb-b-b-"),
    (P::Notify, Mode::Full, "ffff-f-f-"),
    (P::UpdateCheck, Mode::Full, "-------f-"),
    (P::RuntimeModelCloud, Mode::Agents, "aaa----a-"),
];

const DATAGRAM_ONLY: [EgressPurpose; 2] = [P::Discovery, P::DoctorUpnp];

fn mode_of(cell: char) -> Option<Mode> {
    match cell {
        'p' => Some(Mode::Privacy),
        'a' => Some(Mode::Agents),
        'b' => Some(Mode::Backup),
        'f' => Some(Mode::Full),
        '-' => None,
        other => panic!("unknown cell {other}"),
    }
}

/// The refusal the table asks for, `None` when the class is admitted.
fn refusal(mode: Mode, purpose: EgressPurpose, cell: char, class: C) -> Option<EgressError> {
    match mode_of(cell) {
        Some(needed) if mode >= needed => None,
        Some(needed) => Some(EgressError::Denied {
            mode,
            purpose,
            needed,
        }),
        None => Some(EgressError::DeniedAddress {
            mode,
            purpose,
            class,
        }),
    }
}

#[test]
fn the_tables_name_every_purpose() {
    for purpose in P::ALL {
        let rows = ROWS.iter().filter(|(p, ..)| *p == purpose).count();
        let datagram = DATAGRAM_ONLY.iter().filter(|p| **p == purpose).count();
        assert_eq!(rows + datagram, 1, "{purpose}");
    }
}

#[tokio::test]
async fn a_purpose_denied_by_the_mode_is_neither_resolved_nor_connected() {
    let mut denied = 0;
    for mode in Mode::ALL {
        for (purpose, needed, _) in ROWS.into_iter().filter(|(_, needed, _)| mode < *needed) {
            for host in [NAME, "127.0.0.1"] {
                let listener = Listener::new();
                let resolver = FakeResolver::answers(&["127.0.0.1"]);
                let (_mode, connector) = connector(mode, &resolver);
                let request = request(purpose, host, listener.port());
                let expected = EgressError::Denied {
                    mode,
                    purpose,
                    needed,
                };
                assert_eq!(connector.approve(request.clone()).await, Err(expected));
                assert_eq!(connector.connect(request).await.unwrap_err(), expected);
                assert_eq!((resolver.calls(), listener.accepts()), (0, 0), "{expected}");
                denied += 1;
            }
        }
    }
    // Privacy denies five purposes, agents four and backup three, each by name and by literal.
    assert_eq!(denied, 24);
}

#[tokio::test]
async fn a_datagram_only_purpose_is_neither_resolved_nor_connected_in_any_mode() {
    for mode in Mode::ALL {
        for purpose in DATAGRAM_ONLY {
            for host in [NAME, "127.0.0.1", "10.1.2.3"] {
                let listener = Listener::new();
                let resolver = FakeResolver::answers(&["127.0.0.1"]);
                let (_mode, connector) = connector(mode, &resolver);
                let request = request(purpose, host, listener.port());
                let expected = EgressError::DatagramOnly { mode, purpose };
                assert_eq!(connector.approve(request.clone()).await, Err(expected));
                assert_eq!(connector.connect(request).await.unwrap_err(), expected);
                assert_eq!((resolver.calls(), listener.accepts()), (0, 0), "{expected}");
            }
        }
    }
}

/// Every (mode, purpose) that passes the mode, against a loopback target: one connection when the
/// table admits loopback, none otherwise.
#[tokio::test]
async fn an_allowed_purpose_makes_exactly_one_connection() {
    let mut connected = 0;
    for mode in Mode::ALL {
        for (purpose, _, cells) in ROWS.into_iter().filter(|(_, needed, _)| mode >= *needed) {
            let cell = cells.chars().next().expect("a loopback cell");
            let expected = refusal(mode, purpose, cell, C::Loopback);
            for (host, lookups) in [(NAME, 1), ("127.0.0.1", 0)] {
                let listener = Listener::new();
                let resolver = FakeResolver::answers(&["127.0.0.1"]);
                let (_mode, connector) = connector(mode, &resolver);
                let result = connector
                    .connect(request(purpose, host, listener.port()))
                    .await;
                assert_eq!(result.as_ref().err().copied(), expected);
                assert_eq!(resolver.calls(), lookups, "{purpose} in {mode}");
                assert_eq!(listener.accepts(), usize::from(expected.is_none()));
                connected += usize::from(expected.is_none());
            }
        }
    }
    assert_eq!(connected, 2 * (4 * 4 + 3 + 2 + 1));
}

/// Every (mode, purpose, class), for the plain and the IPv4-mapped form of the address. `approve`
/// opens no socket, so addresses beyond loopback can be judged.
#[tokio::test]
async fn every_class_is_judged_by_the_table_in_its_plain_and_mapped_form() {
    for mode in Mode::ALL {
        for (purpose, _, cells) in ROWS.into_iter().filter(|(_, needed, _)| mode >= *needed) {
            assert_eq!(cells.len(), SAMPLES.len());
            for (cell, (text, class)) in cells.chars().zip(SAMPLES) {
                let plain: IpAddr = text.parse().expect("an address");
                let mapped = match plain {
                    IpAddr::V4(v4) => IpAddr::V6(v4.to_ipv6_mapped()),
                    IpAddr::V6(_) => plain,
                };
                let expected = match refusal(mode, purpose, cell, class) {
                    Some(e) => Err(e),
                    None => Ok((SocketAddr::new(plain, 8554), purpose, class)),
                };
                for answer in [plain, mapped] {
                    let resolver = FakeResolver::new(Script::Answers(vec![answer]));
                    let (_mode, connector) = connector(mode, &resolver);
                    let lease = connector.approve(request(purpose, NAME, 8554)).await;
                    let lease = lease.map(|l| (l.addr(), l.purpose(), l.class()));
                    assert_eq!(lease, expected, "{purpose} in {mode}: {answer}");
                }
                let resolver = FakeResolver::new(Script::Never);
                let (_mode, connector) = connector(mode, &resolver);
                let lease = connector.approve(request(purpose, text, 8554)).await;
                let lease = lease.map(|l| (l.addr(), l.purpose(), l.class()));
                assert_eq!(lease, expected, "{purpose} in {mode}: literal {text}");
                assert_eq!(resolver.calls(), 0, "a literal is not looked up");
            }
        }
    }
}

#[tokio::test]
async fn one_refused_answer_refuses_the_whole_name_wherever_it_stands() {
    let needs_full = |mode| EgressError::Denied {
        mode,
        purpose: P::Camera,
        needed: Mode::Full,
    };
    let refused = |mode, class| EgressError::DeniedAddress {
        mode,
        purpose: P::Camera,
        class,
    };
    let table = [
        (Mode::Privacy, "8.8.8.8", needs_full(Mode::Privacy)),
        (Mode::Backup, "8.8.8.8", needs_full(Mode::Backup)),
        (Mode::Privacy, "::ffff:8.8.8.8", needs_full(Mode::Privacy)),
        (Mode::Full, "192.0.2.10", refused(Mode::Full, C::Refused)),
        (Mode::Full, "169.254.7.7", refused(Mode::Full, C::LinkLocal)),
        (Mode::Full, "::", refused(Mode::Full, C::Unspecified)),
    ];
    for (mode, bad, expected) in table {
        for answers in [
            ["127.0.0.1", "10.1.2.3", bad],
            ["127.0.0.1", bad, "10.1.2.3"],
            [bad, "127.0.0.1", "10.1.2.3"],
        ] {
            let listener = Listener::new();
            let resolver = FakeResolver::answers(&answers);
            let (_mode, connector) = connector(mode, &resolver);
            let request = request(P::Camera, NAME, listener.port());
            let error = connector.connect(request.clone()).await.unwrap_err();
            assert_eq!(error, expected, "{answers:?}");
            assert_eq!(connector.approve(request).await, Err(expected));
            assert_eq!(listener.accepts(), 0, "{answers:?}");
        }
    }
}

#[tokio::test]
async fn the_error_names_the_class_of_the_first_refused_answer() {
    let resolver = FakeResolver::answers(&["10.1.2.3", "192.0.2.10", "169.254.7.7"]);
    let (_mode, connector) = connector(Mode::Full, &resolver);
    assert_eq!(
        connector.approve(request(P::Camera, NAME, 554)).await,
        Err(EgressError::DeniedAddress {
            mode: Mode::Full,
            purpose: P::Camera,
            class: C::Refused,
        })
    );
}

/// ADR 0014 4.2 step 2a: four addresses and the mapped spellings, for every purpose and mode.
#[tokio::test]
async fn a_metadata_address_is_refused_for_every_purpose_in_every_mode() {
    let spellings = [
        "169.254.169.254",
        "::ffff:169.254.169.254",
        "::ffff:a9fe:a9fe",
        "100.100.100.200",
        "::ffff:100.100.100.200",
        "::ffff:6464:64c8",
        "fd00:ec2::254",
        "fd20:ce::254",
    ];
    for mode in Mode::ALL {
        for (purpose, needed, _) in ROWS {
            let expected = if mode >= needed {
                EgressError::DeniedMetadata { mode, purpose }
            } else {
                EgressError::Denied {
                    mode,
                    purpose,
                    needed,
                }
            };
            for bad in spellings {
                // Behind a refused class too: the metadata set is checked before the classes.
                for answers in [&[bad][..], &["127.0.0.1", bad], &["192.0.2.10", bad]] {
                    let listener = Listener::new();
                    let resolver = FakeResolver::answers(answers);
                    let (_mode, connector) = connector(mode, &resolver);
                    let request = request(purpose, NAME, listener.port());
                    let error = connector.connect(request).await.unwrap_err();
                    assert_eq!(error, expected, "{purpose} in {mode}: {answers:?}");
                    assert_eq!(listener.accepts(), 0);
                }
            }
            for literal in ["169.254.169.254", "100.100.100.200", "fd20:ce::254"] {
                let (_mode, connector) = connector(mode, &FakeResolver::answers(&[]));
                let request = request(purpose, literal, 80);
                assert_eq!(connector.approve(request).await, Err(expected));
            }
        }
    }
}

#[tokio::test]
async fn the_neighbours_of_the_metadata_addresses_are_judged_by_their_class() {
    for neighbour in [
        "100.100.100.199",
        "100.100.100.201",
        "fd00:ec2::253",
        "fd20:ce::255",
    ] {
        let (_mode, connector) = connector(Mode::Privacy, &FakeResolver::answers(&[neighbour]));
        let lease = connector.approve(request(P::Camera, NAME, 554)).await;
        assert!(lease.is_ok(), "{neighbour}");
    }
}

#[tokio::test]
async fn sixteen_answers_are_accepted_and_seventeen_or_none_refused() {
    let (mode, purpose) = (Mode::Privacy, P::Camera);
    let table = [
        (0, Some(EgressError::NoAnswers { mode, purpose })),
        (1, None),
        (15, None),
        (16, None),
        (17, Some(EgressError::TooManyAnswers { mode, purpose })),
        (400, Some(EgressError::TooManyAnswers { mode, purpose })),
    ];
    for (count, expected) in table {
        let listener = Listener::new();
        let resolver = FakeResolver::answers(&vec!["127.0.0.1"; count]);
        let (_mode, connector) = connector(mode, &resolver);
        let request = request(purpose, NAME, listener.port());
        assert_eq!(connector.approve(request.clone()).await.err(), expected);
        assert_eq!(connector.connect(request).await.err(), expected, "{count}");
        assert_eq!(listener.accepts(), usize::from(expected.is_none()));
    }
}

#[tokio::test]
async fn the_sixteenth_answer_is_judged_too() {
    let mut answers = vec!["127.0.0.1"; 15];
    answers.push("8.8.8.8");
    let (_mode, connector) = connector(Mode::Privacy, &FakeResolver::answers(&answers));
    let error = connector.approve(request(P::Camera, NAME, 554)).await;
    assert!(matches!(error, Err(EgressError::Denied { .. })));
}

#[tokio::test]
async fn a_failed_lookup_is_its_own_error() {
    let resolver = FakeResolver::new(Script::Fails);
    let (_mode, connector) = connector(Mode::Privacy, &resolver);
    let error = connector.connect(request(P::Camera, NAME, 554)).await;
    assert_eq!(
        error.unwrap_err(),
        EgressError::ResolveFailed {
            mode: Mode::Privacy,
            purpose: P::Camera,
        }
    );
    assert_eq!(resolver.calls(), 1, "a failed lookup is not repeated");
    assert_eq!(resolver.names(), [NAME]);
}

#[tokio::test]
async fn approve_opens_no_connection() {
    let listener = Listener::new();
    let resolver = FakeResolver::answers(&["127.0.0.1", "10.1.2.3"]);
    let (_mode, connector) = connector(Mode::Privacy, &resolver);
    let request = request(P::Camera, NAME, listener.port());
    let lease = connector.approve(request).await.expect("a lease");
    assert_eq!(lease.addr(), listener.addr(), "the first answer");
    assert_eq!((resolver.calls(), listener.accepts()), (1, 0));
}

#[tokio::test]
async fn the_stream_reaches_the_peer() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("address");
    let (_mode, connector) = connector(Mode::Privacy, &FakeResolver::answers(&[]));
    let mut client = connector
        .connect(request(P::Camera, "127.0.0.1", addr.port()))
        .await
        .expect("connected");
    assert_eq!(client.peer_addr().expect("peer"), addr);
    let (mut server, _) = listener.accept().await.expect("accept");
    client.write_all(b"ping").await.expect("write");
    let mut got = [0; 4];
    server.read_exact(&mut got).await.expect("read");
    assert_eq!(&got, b"ping");
}

#[tokio::test]
async fn a_mapped_answer_is_dialled_in_its_ipv4_form() {
    let listener = Listener::new();
    let resolver = FakeResolver::answers(&["::ffff:127.0.0.1"]);
    let (_mode, connector) = connector(Mode::Privacy, &resolver);
    let request = request(P::Camera, NAME, listener.port());
    let stream = connector.connect(request).await.expect("connected");
    assert_eq!(stream.peer_addr().expect("peer"), listener.addr());
}

#[tokio::test]
async fn the_next_answer_is_tried_when_one_refuses_and_nothing_is_resolved_again() {
    let listener = Listener::new();
    let (_held, port) = refusing([127, 0, 0, 2], listener.port());
    let resolver = FakeResolver::answers(&["127.0.0.2", "127.0.0.1"]);
    let (_mode, connector) = connector(Mode::Privacy, &resolver);
    let stream = connector.connect(request(P::Camera, NAME, port)).await;
    assert_eq!(
        stream.expect("connected").peer_addr().expect("peer"),
        listener.addr()
    );
    assert_eq!((resolver.calls(), listener.accepts()), (1, 1));
}

#[tokio::test]
async fn the_answers_are_tried_in_their_order() {
    let first = Listener::new();
    let other = std::net::TcpListener::bind(("127.0.0.2", first.port())).expect("bind");
    let second = other.local_addr().expect("address");
    for (answers, peer) in [
        (["127.0.0.1", "127.0.0.2"], first.addr()),
        (["127.0.0.2", "127.0.0.1"], second),
    ] {
        let (_mode, connector) = connector(Mode::Privacy, &FakeResolver::answers(&answers));
        let request = request(P::Camera, NAME, first.port());
        let stream = connector.connect(request).await.expect("connected");
        assert_eq!(stream.peer_addr().expect("peer"), peer);
    }
}

#[tokio::test]
async fn a_refused_connection_is_unreachable_and_not_a_denial() {
    let (_held, port) = refusing([127, 0, 0, 1], 0);
    let resolver = FakeResolver::answers(&["127.0.0.1", "127.0.0.1"]);
    let (_mode, connector) = connector(Mode::Privacy, &resolver);
    let error = connector.connect(request(P::Camera, NAME, port)).await;
    assert_eq!(
        error.unwrap_err(),
        EgressError::Unreachable {
            mode: Mode::Privacy,
            purpose: P::Camera,
        }
    );
    assert_eq!(resolver.calls(), 1, "a failed connection resolves nothing");
}

/// tokio's paused clock moves only when nothing else can run, and to the next deadline.
fn assert_took_the_whole_timeout(start: Instant) {
    let over = start.elapsed().checked_sub(REQUEST_TIMEOUT);
    assert!(
        over.is_some_and(|over| over < Duration::from_millis(10)),
        "took {:?}",
        start.elapsed()
    );
}

#[tokio::test(start_paused = true)]
async fn a_silent_resolver_is_given_up_after_the_request_timeout() {
    let (mode, purpose) = (Mode::Privacy, P::Camera);
    let (_mode, connector) = connector(mode, &FakeResolver::new(Script::Never));
    let expected = EgressError::ResolveTimedOut { mode, purpose };
    let start = Instant::now();
    let error = connector.connect(request(purpose, NAME, 554)).await;
    assert_eq!(error.unwrap_err(), expected);
    assert_took_the_whole_timeout(start);
    let start = Instant::now();
    let lease = connector.approve(request(purpose, NAME, 554)).await;
    assert_eq!(lease, Err(expected));
    assert_took_the_whole_timeout(start);
}

/// The lookup takes 4 s of the time and two addresses ignore the connection: one deadline.
#[tokio::test(start_paused = true)]
async fn the_lookup_and_all_connection_attempts_share_one_timeout() {
    let (mode, purpose) = (Mode::Privacy, P::Camera);
    let hole = BlackHole::new();
    let answers = common::addrs(&["127.0.0.1", "127.0.0.1"]);
    let resolver = FakeResolver::new(Script::Late(Duration::from_secs(4), answers));
    let (_mode, connector) = connector(mode, &resolver);
    let start = Instant::now();
    let error = connector.connect(request(purpose, NAME, hole.port())).await;
    assert_eq!(
        error.unwrap_err(),
        EgressError::Unreachable { mode, purpose }
    );
    assert_took_the_whole_timeout(start);
}

#[tokio::test]
async fn a_changed_mode_applies_to_the_next_request_of_the_same_connector() {
    let listener = Listener::new();
    let resolver = FakeResolver::answers(&["127.0.0.1"]);
    let (sender, connector) = connector(Mode::Privacy, &resolver);
    let camera = connector.for_camera(CameraId::new("cam-a").expect("an id"));
    for (mode, allowed) in [
        (Mode::Privacy, false),
        (Mode::Backup, true),
        (Mode::Agents, false),
        (Mode::Full, true),
    ] {
        sender.send(mode).expect("a receiver");
        for handle in [&connector, &camera] {
            let request = request(P::Backup, NAME, listener.port());
            assert_eq!(handle.connect(request).await.is_ok(), allowed, "{mode}");
            assert_eq!(listener.accepts(), usize::from(allowed), "{mode}");
        }
    }
    drop(sender);
    let request = request(P::Backup, NAME, listener.port());
    assert!(connector.connect(request).await.is_ok(), "the last mode");
}

/// What the camera sources need of a connector (#317): shared between tasks, and a stream they
/// can read and write.
#[test]
fn the_connector_fits_a_camera_source() {
    fn source<C>(_: &C)
    where
        C: Connector<Stream: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>
            + Send
            + Sync
            + 'static,
    {
    }
    let (_sender, receiver) = tokio::sync::watch::channel(Mode::Privacy);
    source(&wardenlens_egress::TokioConnector::new(
        receiver,
        wardenlens_egress::SystemResolver,
    ));
}
