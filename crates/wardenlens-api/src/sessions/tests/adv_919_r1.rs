//! Adversarial tests of the refusals before the password check (#919, round 1).

use super::*;

fn lines(ip: &str) -> Vec<String> {
    crate::tests::captured()
        .lines()
        .filter(|l| l.contains("before the password check") && l.contains(&format!("peer={ip} ")))
        .map(str::to_owned)
        .collect()
}

fn with_origin(origin: axum::http::HeaderValue, peer: &str) -> Request<Body> {
    let mut r = login_req("alice", PW).build();
    let addr: SocketAddr = peer.parse().unwrap();
    r.extensions_mut().insert(ConnectInfo(addr));
    r.headers_mut().insert("origin", origin);
    r
}

/// What a browser that follows the Fetch standard sends for a same-origin `POST` of a page with `Referrer-Policy:
/// no-referrer`: refused (ADR 0009 section 4.2) even with the right password, and the log says `"null"`, no address.
#[tokio::test]
async fn an_origin_of_null_is_refused_with_the_right_password_and_logged_as_null() {
    crate::tests::capture();
    let value = axum::http::HeaderValue::from_static("null");
    let resp = harness()
        .app
        .oneshot(with_origin(value, "198.51.100.91:1"))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let got = lines("198.51.100.91");
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(
        got[0].ends_with(r#"reason=Origin origin="null""#),
        "{got:?}"
    );
}

/// Every byte a header can hold, in the middle of the origin: one line each, printable ASCII only.
#[tokio::test]
async fn no_byte_of_an_origin_breaks_the_log_line() {
    crate::tests::capture();
    let mut tried = 0;
    for b in 0..=u8::MAX {
        let Ok(value) = axum::http::HeaderValue::from_bytes(&[b'x', b, b'y']) else {
            continue;
        };
        tried += 1;
        let ip = format!("198.18.0.{b}");
        let resp = harness()
            .app
            .oneshot(with_origin(value, &format!("{ip}:1")))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{b}");
        let got = lines(&ip);
        assert_eq!(got.len(), 1, "{b}: {got:?}");
        let (_, shown) = got[0].split_once(" origin=").unwrap();
        assert!(
            shown.bytes().all(|c| (0x20..0x7f).contains(&c)),
            "{b}: {shown:?}"
        );
    }
    assert!(tried > 200, "{tried}");
}
