//! Unit tests of `listeners`.

use std::net::TcpStream;

use super::*;
use crate::testkit::http;

#[test]
fn a_tcp_recorder_counts_each_connection_once_and_exactly() {
    let r = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let port = r.port().unwrap();
    assert_ne!(port, 0);
    assert_ne!(port, 8080);
    assert_eq!(r.connections(), 0, "nothing connected yet");
    let _a = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    assert_eq!(r.connections(), 1);
    assert_eq!(r.connections(), 1, "counting again does not count again");
    let _b = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    let _c = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    assert_eq!(r.connections(), 3);
}

/// A connection is not a request: a bare connect (what Chrome's navigation preconnect makes) is counted as
/// a connection and not as a request, until a byte arrives on it.
#[test]
fn a_connection_without_bytes_is_not_a_request_and_one_with_bytes_is_counted_once() {
    use std::io::Write as _;
    let r = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let port = r.port().unwrap();
    let mut idle = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    assert_eq!((r.connections(), r.requests()), (1, 0));
    idle.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
    assert_eq!(
        r.requests(),
        1,
        "the bytes of a connection already accepted"
    );
    assert_eq!(r.requests(), 1, "counted once");
    // A second connection that sends at once, never read before: found in the backlog and read.
    let mut quick = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    quick.write_all(b"x").unwrap();
    drop(quick);
    assert_eq!(r.requests(), 2, "bytes then close are still a request");
    assert_eq!(r.connections(), 2);
    // A connection that closes without a byte is a connection and never a request.
    drop(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap());
    assert_eq!((r.connections(), r.requests()), (3, 2));
    drop(idle);
}

#[test]
fn the_foreign_stand_in_is_a_loopback_address_that_is_not_the_origin() {
    assert!(FOREIGN.is_loopback());
    assert_ne!(FOREIGN, Ipv4Addr::LOCALHOST);
    // 127.0.0.2 is bindable on this host: the stand-in is a real listener.
    let r = TcpRecorder::bind(FOREIGN).unwrap();
    let _a = TcpStream::connect((FOREIGN, r.port().unwrap())).unwrap();
    assert_eq!(r.connections(), 1);
}

#[test]
fn a_udp_recorder_counts_each_datagram_and_only_what_was_sent_to_it() {
    let r = UdpRecorder::bind(FOREIGN).unwrap();
    let port = r.port().unwrap();
    assert_eq!(r.datagrams(), 0);
    let tx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    tx.send_to(b"a", (FOREIGN, port)).unwrap();
    tx.send_to(&[0_u8; 1500], (FOREIGN, port)).unwrap();
    assert_eq!(r.datagrams(), 2);
    assert_eq!(r.datagrams(), 2);
    // A datagram to another port of the same address is not counted.
    let other = UdpRecorder::bind(FOREIGN).unwrap();
    tx.send_to(b"b", (FOREIGN, other.port().unwrap())).unwrap();
    assert_eq!(r.datagrams(), 2);
    assert_eq!(other.datagrams(), 1);
}

#[tokio::test]
async fn the_plain_page_answers_its_page_at_the_root_without_any_csp_and_404_elsewhere() {
    let p = PlainPage::start("<!doctype html><title>plain</title>")
        .await
        .unwrap();
    assert_ne!(p.port(), 8080);
    assert_eq!(p.url(), format!("http://127.0.0.1:{}/", p.port()));
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, p.port()));
    let root = http(addr, "GET", "/", &[], b"").await;
    assert_eq!(root.status, 200);
    assert_eq!(root.text(), "<!doctype html><title>plain</title>");
    assert!(
        root.header("content-security-policy").is_none(),
        "the point of the plain page"
    );
    assert!(
        root.header("content-type")
            .unwrap()
            .starts_with("text/html")
    );
    for path in ["/favicon.ico", "/x", "//"] {
        assert_eq!(
            http(addr, "GET", path, &[], b"").await.status,
            404,
            "{path}"
        );
    }
}

#[tokio::test]
async fn an_idle_connection_does_not_hold_up_the_next_one() {
    let p = PlainPage::start("x").await.unwrap();
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, p.port()));
    // Chrome's speculative connection: opened, never written to.
    let idle = TcpStream::connect(addr).unwrap();
    assert_eq!(http(addr, "GET", "/", &[], b"").await.status, 200);
    drop(idle);
}

#[tokio::test]
async fn a_dropped_plain_page_stops_listening() {
    let p = PlainPage::start("x").await.unwrap();
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, p.port()));
    drop(p);
    let gone = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            if tokio::net::TcpStream::connect(addr).await.is_err() {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(gone.is_ok(), "the listener outlived the PlainPage");
}

#[test]
fn only_a_get_of_a_path_is_understood() {
    for (head, want) in [
        (&b"GET / HTTP/1.1\r\nHost: x\r\n\r\n"[..], Some("/")),
        (b"GET /a/b?c=1 HTTP/1.0\r\n\r\n", Some("/a/b?c=1")),
        (b"POST / HTTP/1.1\r\n\r\n", None),
        (b"GET / SPDY/3\r\n\r\n", None),
        (b"GET /\r\n\r\n", None),
        (b"GET / HTTP/1.1 extra\r\n\r\n", None),
        (b"GET / HTTP/1.1", None),
        (b"\xff\xfe\r\n", None),
        (b"", None),
    ] {
        assert_eq!(
            request_path(head),
            want,
            "{:?}",
            String::from_utf8_lossy(head)
        );
    }
}

#[tokio::test]
async fn a_request_head_that_never_ends_is_dropped_at_the_cap() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let p = PlainPage::start("x").await.unwrap();
    let mut s = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, p.port()))
        .await
        .unwrap();
    // More than MAX_HEAD without a blank line: the server gives up on it and answers 404, not the page.
    let junk = vec![b'a'; MAX_HEAD + 1024];
    let _ignored = s.write_all(&junk).await;
    let mut buf = Vec::new();
    let _closed = tokio::time::timeout(std::time::Duration::from_secs(30), s.read_to_end(&mut buf))
        .await
        .expect("the server never closed the connection");
    assert!(
        !String::from_utf8_lossy(&buf).starts_with("HTTP/1.1 200"),
        "an unterminated head was answered as a request"
    );
}

/// `Error::Server` names what was being done and carries the OS error (ERR-6): an address that is not on
/// this host cannot be bound.
#[test]
fn a_listener_that_cannot_be_bound_is_a_server_error_naming_the_step_and_the_cause() {
    let not_ours = Ipv4Addr::new(192, 0, 2, 1);
    let err = TcpRecorder::bind(not_ours).unwrap_err();
    let msg = err.to_string();
    assert!(
        matches!(&err, Error::Server { what, .. } if what.contains("recording TCP listener")),
        "{msg}"
    );
    assert!(
        msg.contains("the test server") && msg.contains("binding"),
        "{msg}"
    );
    let err = UdpRecorder::bind(not_ours).unwrap_err();
    assert!(
        matches!(&err, Error::Server { what, .. } if what.contains("recording UDP socket")),
        "{err}"
    );
}

#[test]
fn a_look_at_a_connection_is_classified_and_any_unexpected_error_is_suspicious() {
    assert_eq!(classify_peek(&Ok(1)), Look::Data);
    assert_eq!(classify_peek(&Ok(7)), Look::Data);
    assert_eq!(classify_peek(&Ok(0)), Look::Closed);
    for kind in [ErrorKind::WouldBlock, ErrorKind::Interrupted] {
        assert_eq!(
            classify_peek(&Err(io::Error::from(kind))),
            Look::Idle,
            "{kind:?}"
        );
    }
    for kind in [
        ErrorKind::ConnectionReset,
        ErrorKind::ConnectionAborted,
        ErrorKind::BrokenPipe,
        ErrorKind::PermissionDenied,
        ErrorKind::Other,
    ] {
        assert_eq!(
            classify_peek(&Err(io::Error::from(kind))),
            Look::Suspicious,
            "{kind:?}"
        );
    }
    assert!(!accept_error_is_suspicious(&io::Error::from(
        ErrorKind::WouldBlock
    )));
    assert!(!accept_error_is_suspicious(&io::Error::from(
        ErrorKind::Interrupted
    )));
    assert!(accept_error_is_suspicious(&io::Error::from(
        ErrorKind::ConnectionAborted
    )));
    assert!(accept_error_is_suspicious(&io::Error::from(
        ErrorKind::PermissionDenied
    )));
}
