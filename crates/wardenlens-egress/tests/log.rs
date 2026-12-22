//! The `egress` event and the error texts (#349, ADR 0014 4.3). Every test here that logs
//! installs a subscriber, in a binary of its own, so no other test decides whether an event is recorded.

#![expect(
    clippy::expect_used,
    reason = "test support helpers of an integration test (clippy.toml allows this only inside #[test] fns)"
)]

#[expect(dead_code, reason = "this binary needs a part of the fakes")]
mod common;

use std::io::Write;
use std::sync::{Arc, Mutex};

use common::{BlackHole, FakeResolver, Listener, NAME, Script, connector, refusing, request};
use tracing_subscriber::fmt::MakeWriter;
use wardenlens_core::camera::CameraId;
use wardenlens_core::mode::{Connector, EgressError, EgressPurpose, Mode};
use wardenlens_egress::TokioConnector;

use EgressPurpose as P;

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("lock").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Captured {
    type Writer = Self;
    fn make_writer(&'a self) -> Self {
        self.clone()
    }
}

impl Captured {
    /// Records everything this thread logs, at every level, until the guard is dropped.
    fn install() -> (Self, tracing::subscriber::DefaultGuard) {
        let captured = Self::default();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_target(false)
            .without_time()
            .with_writer(captured.clone())
            .finish();
        (captured, tracing::subscriber::set_default(subscriber))
    }

    /// Takes what was logged since the last call, one trimmed line per event.
    fn take(&self) -> Vec<String> {
        let bytes = std::mem::take(&mut *self.0.lock().expect("lock"));
        let text = String::from_utf8(bytes).expect("utf-8");
        text.lines().map(|l| l.trim().to_owned()).collect()
    }
}

fn camera(connector: &TokioConnector<FakeResolver>) -> TokioConnector<FakeResolver> {
    connector.for_camera(CameraId::new("cam-a").expect("an id"))
}

/// One line per decision, exactly: the fields of the event are a closed list.
#[tokio::test]
async fn each_decision_logs_one_event_with_exactly_its_fields() {
    let (captured, _guard) = Captured::install();
    let answers = |ips: &[&str]| FakeResolver::answers(ips);
    let table = [
        (
            Mode::Privacy,
            P::Camera,
            answers(&["127.0.0.1", "10.1.2.3"]),
            r#"INFO egress purpose="camera" camera="cam-a" decision="allow" class=Loopback"#,
        ),
        (
            Mode::Privacy,
            P::Camera,
            answers(&["8.8.8.8"]),
            r#"WARN egress purpose="camera" camera="cam-a" decision="deny_mode" needed="full""#,
        ),
        (
            Mode::Agents,
            P::Backup,
            answers(&["127.0.0.1"]),
            r#"WARN egress purpose="backup" camera="cam-a" decision="deny_mode" needed="backup""#,
        ),
        (
            Mode::Full,
            P::Camera,
            answers(&["127.0.0.1", "192.0.2.10"]),
            r#"WARN egress purpose="camera" camera="cam-a" decision="deny_class" class=Refused"#,
        ),
        (
            Mode::Privacy,
            P::Camera,
            answers(&["100.100.100.200"]),
            r#"WARN egress purpose="camera" camera="cam-a" decision="deny_class" class=Cgnat"#,
        ),
        (
            Mode::Privacy,
            P::Discovery,
            answers(&["10.1.2.3"]),
            r#"WARN egress purpose="discovery" camera="cam-a" decision="deny_class""#,
        ),
        (
            Mode::Privacy,
            P::Camera,
            answers(&[]),
            r#"WARN egress purpose="camera" camera="cam-a" decision="deny_answers""#,
        ),
        (
            Mode::Privacy,
            P::Camera,
            answers(&["127.0.0.1"; 17]),
            r#"WARN egress purpose="camera" camera="cam-a" decision="deny_answers""#,
        ),
        (
            Mode::Privacy,
            P::Camera,
            FakeResolver::new(Script::Fails),
            r#"WARN egress purpose="camera" camera="cam-a" decision="deny_answers""#,
        ),
    ];
    for (mode, purpose, resolver, expected) in table {
        let listener = Listener::new();
        let (_mode, plain) = connector(mode, &resolver);
        let request = request(purpose, NAME, listener.port());
        let _ = camera(&plain).connect(request.clone()).await;
        assert_eq!(captured.take(), [expected], "connect");
        let _ = camera(&plain).approve(request.clone()).await;
        assert_eq!(captured.take(), [expected], "approve");
        let _ = plain.approve(request).await;
        let without_camera = expected.replace(r#" camera="cam-a""#, "");
        assert_eq!(captured.take(), [without_camera], "no camera");
    }
}

#[tokio::test]
async fn a_failed_connection_is_logged_as_the_allow_it_was() {
    let (captured, _guard) = Captured::install();
    let (_held, port) = refusing([127, 0, 0, 1], 0);
    let (_mode, plain) = connector(Mode::Privacy, &FakeResolver::answers(&[]));
    let result = plain.connect(request(P::Camera, "127.0.0.1", port)).await;
    assert!(result.is_err());
    let expected = r#"INFO egress purpose="camera" decision="allow" class=Loopback"#;
    assert_eq!(captured.take(), [expected]);
}

#[tokio::test]
async fn a_request_dropped_while_it_connects_is_logged_once() {
    let (captured, _guard) = Captured::install();
    let hole = BlackHole::new();
    let (_mode, plain) = connector(Mode::Privacy, &FakeResolver::answers(&[]));
    let mut connecting = Box::pin(plain.connect(request(P::Camera, "127.0.0.1", hole.port())));
    tokio::select! {
        biased;
        _ = &mut connecting => unreachable!("nothing accepts"),
        () = std::future::ready(()) => {}
    }
    assert_eq!(captured.take(), [""; 0], "not over yet");
    drop(connecting);
    let expected = r#"INFO egress purpose="camera" decision="allow" class=Loopback"#;
    assert_eq!(captured.take(), [expected]);
}

/// Every purpose, mode and kind of target, by name and by literal: neither a log line nor an error
/// text holds the name, an address in any spelling, or the port.
#[tokio::test]
async fn no_event_and_no_error_holds_the_host_the_address_or_the_port() {
    let (captured, _guard) = Captured::install();
    let targets: [(&str, &[&str]); 7] = [
        ("127.0.0.1", &["127.0.0.1", "7f00:1", "7f000001"]),
        ("10.1.2.3", &["10.1.2.3", "a01:203", "0a010203"]),
        ("8.8.8.8", &["8.8.8.8", "808:808", "08080808"]),
        ("192.0.2.10", &["192.0.2.10", "c000:20a", "c000020a"]),
        ("169.254.169.254", &["169.254", "a9fe"]),
        ("fd12:3456::1", &["fd12", "3456"]),
        ("fd20:ce::254", &["fd20", "::254"]),
    ];
    let (_held, port) = refusing([127, 0, 0, 1], 0);
    let port_text = port.to_string();
    let mut events = 0;
    for mode in Mode::ALL {
        for purpose in P::ALL {
            for (address, renderings) in targets {
                for host in [NAME, address] {
                    let resolver = FakeResolver::answers(&[address]);
                    let (_mode, plain) = connector(mode, &resolver);
                    let connector = camera(&plain);
                    let request = request(purpose, host, port);
                    let mut texts = vec![format!("{connector:?}")];
                    match connector.approve(request.clone()).await {
                        Ok(lease) => texts.push(format!("{lease:?}")),
                        Err(e) => texts.push(format!("{e} {e:?}")),
                    }
                    let mut expected = 1;
                    // Only loopback is dialled for real.
                    if address == "127.0.0.1" {
                        let e = connector.connect(request).await.unwrap_err();
                        texts.push(format!("{e} {e:?}"));
                        expected = 2;
                    }
                    let lines = captured.take();
                    assert_eq!(lines.len(), expected, "one event per request");
                    events += lines.len();
                    texts.extend(lines);
                    for text in texts {
                        assert!(!text.contains("example"), "{text}");
                        assert!(!text.contains(&port_text), "{text}");
                        for rendering in renderings {
                            assert!(!text.contains(rendering), "{text}");
                        }
                    }
                }
            }
        }
    }
    assert_eq!(events, 4 * 11 * 2 * 8);
}

/// The fake resolver's error quotes the name, as a real one may.
#[tokio::test]
async fn the_error_of_a_failed_lookup_does_not_quote_the_resolver() {
    let (captured, _guard) = Captured::install();
    let (_mode, plain) = connector(Mode::Privacy, &FakeResolver::new(Script::Fails));
    let error = plain.connect(request(P::Camera, NAME, 554)).await;
    let error = error.unwrap_err();
    let text = format!("{error} {error:?} {:?}", captured.take());
    assert!(!text.contains("example"), "{text}");
    assert!(text.contains("could not be resolved"), "{text}");
}

#[test]
fn each_error_text_names_its_cause_the_purpose_and_the_mode() {
    let (mode, purpose) = (Mode::Privacy, P::Camera);
    let table = [
        (
            EgressError::DeniedMetadata { mode, purpose },
            "denied: the host is a cloud metadata address",
        ),
        (
            EgressError::DatagramOnly { mode, purpose },
            "denied: the purpose is for datagrams only",
        ),
        (
            EgressError::TooManyAnswers { mode, purpose },
            "denied: the name resolved to too many addresses",
        ),
        (
            EgressError::NoAnswers { mode, purpose },
            "failed: the name resolved to no address",
        ),
        (
            EgressError::ResolveFailed { mode, purpose },
            "failed: the name could not be resolved",
        ),
        (
            EgressError::ResolveTimedOut { mode, purpose },
            "failed: resolving the name timed out",
        ),
        (
            EgressError::Unreachable { mode, purpose },
            "allowed but the connection failed",
        ),
    ];
    for (error, cause) in table {
        let text = error.to_string();
        assert!(text.ends_with(cause), "{text}");
        assert!(text.starts_with("egress for purpose camera in mode privacy "));
    }
}
