//! The one `debug` event of a completed handshake carries the negotiated group and no key material (ADR 0016
//! Decision 8, SEC-6). This is the only test in its binary on purpose: tracing caches whether a callsite is enabled,
//! and a parallel test that runs the same code without a subscriber would turn the event off for this thread.
#![expect(clippy::unwrap_used, reason = "test code")]

mod common;

use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use common::{NAME, Pki};
use tokio::io::duplex;
use wardenlens_tls::testing::TestClient;
use wardenlens_tls::{ServerIdentity, ServerTlsConfig};

#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Vec<u8>>>);

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Sink {
    type Writer = Sink;
    fn make_writer(&'a self) -> Sink {
        self.clone()
    }
}

#[tokio::test(flavor = "current_thread")]
async fn accept_logs_one_debug_event_with_the_group_and_no_key_material() {
    let pki = Pki::new();
    let leaf = pki.leaf(&[NAME]);
    let server = ServerTlsConfig::new(
        &ServerIdentity::from_pem(leaf.cert_pem.as_bytes(), leaf.key_pem.as_bytes()).unwrap(),
    )
    .unwrap();
    let sink = Sink::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .with_writer(sink.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let client = TestClient::hybrid_first(pki.ca_pem.as_bytes(), NAME).unwrap();
    let (a, b) = duplex(16 * 1024);
    let acceptor = server.acceptor();
    let (c, s) = tokio::join!(client.connect(a), acceptor.accept(b));
    c.unwrap();
    s.unwrap();
    let log = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(
        log.contains("DEBUG") && log.contains("kx_group=Some(X25519Mlkem768)"),
        "{log}"
    );
    assert!(
        !log.contains(leaf.key_pem.lines().nth(1).unwrap()) && !log.contains("PRIVATE"),
        "{log}"
    );
}
