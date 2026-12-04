//! The client class of a live request (ADR 0008 section 8, ticket #500): who may use HTTP live.
//!
//! The classifier is the pure core function ([`ClientClassifier`], from `live.local_networks`,
//! the tailnet prefixes and `api.trusted_proxies`); this module only gathers its inputs from a
//! request: the TCP peer (`ConnectInfo`, which the accept loop puts in every request) and the
//! forwarding headers. It is transport-independent, so the live WebSocket (#304) classes its
//! upgrade request with the same [`client_class`].
//!
//! **Fail-safe.** A request with no peer address is [`ClientClass::Remote`], the class that may
//! use the WebSocket only: the class is not a security boundary (both transports authenticate
//! alike) and a misclassified client is only moved to the transport that always works. A header
//! that is not valid UTF-8 is passed to the classifier as an empty line, which it counts as a
//! malformed entry (`Remote`), and at most [`MAX_FORWARDED_ENTRIES`] plus one lines are looked at
//! (SEC-2): every line holds at least one entry, so the rest could only make the request `Remote`.

use std::net::SocketAddr;

use axum::http::HeaderMap;
use wardenlens_core::live::{ClientClass, ClientClassifier, ForwardHeaders, MAX_FORWARDED_ENTRIES};

/// Classes a request from its TCP `peer` and its `headers`.
pub(crate) fn client_class(
    classifier: &ClientClassifier,
    peer: Option<SocketAddr>,
    headers: &HeaderMap,
) -> ClientClass {
    let Some(peer) = peer else {
        return ClientClass::Remote;
    };
    let lines: Vec<&str> = headers
        .get_all("x-forwarded-for")
        .iter()
        .take(MAX_FORWARDED_ENTRIES.saturating_add(1))
        .map(|v| v.to_str().unwrap_or(""))
        .collect();
    let forward = ForwardHeaders {
        forwarded: headers.contains_key("forwarded"),
        x_real_ip: headers.contains_key("x-real-ip"),
        x_forwarded_for: (!lines.is_empty()).then_some(lines.as_slice()),
    };
    classifier.classify(peer.ip(), &forward)
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;
    use wardenlens_core::live::{ClassifierConfig, IpNet};

    use super::*;

    fn headers(lines: &[(&'static str, &[u8])]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (name, value) in lines {
            h.append(*name, HeaderValue::from_bytes(value).unwrap());
        }
        h
    }

    fn addr(s: &str) -> Option<SocketAddr> {
        s.parse().ok()
    }

    fn default() -> ClientClassifier {
        ClientClassifier::new(ClassifierConfig::default())
    }

    fn trusting_loopback() -> ClientClassifier {
        ClientClassifier::new(ClassifierConfig {
            trusted_proxies: vec!["127.0.0.1/32".parse::<IpNet>().unwrap()],
            ..ClassifierConfig::default()
        })
    }

    #[test]
    fn no_peer_address_is_remote() {
        assert_eq!(
            client_class(&default(), None, &HeaderMap::new()),
            ClientClass::Remote
        );
    }

    /// A peer, its header lines and the class it gets.
    type Case<'a> = (&'a str, &'a [(&'static str, &'a [u8])], ClientClass);

    #[test]
    fn the_peer_and_the_forwarding_headers_decide() {
        let table: &[Case<'_>] = &[
            ("127.0.0.1:1", &[], ClientClass::Local),
            ("203.0.113.9:1", &[], ClientClass::Remote),
            ("100.64.0.1:1", &[], ClientClass::Remote),
            (
                "127.0.0.1:1",
                &[("forwarded", b"for=1.2.3.4")],
                ClientClass::Remote,
            ),
            (
                "127.0.0.1:1",
                &[("x-real-ip", b"1.2.3.4")],
                ClientClass::Remote,
            ),
            (
                "127.0.0.1:1",
                &[("x-forwarded-for", b"10.0.0.1")],
                ClientClass::Remote,
            ),
        ];
        for (peer, lines, want) in table {
            assert_eq!(
                client_class(&default(), addr(peer), &headers(lines)),
                *want,
                "{peer} {lines:?}"
            );
        }
    }

    /// Several `X-Forwarded-For` lines are joined in order (the classifier scans from the right).
    #[test]
    fn several_forwarded_for_lines_are_all_passed_on() {
        let both = headers(&[
            ("x-forwarded-for", b"203.0.113.9"),
            ("x-forwarded-for", b"192.168.1.5"),
        ]);
        assert_eq!(
            client_class(&trusting_loopback(), addr("127.0.0.1:1"), &both),
            ClientClass::Local
        );
        let swapped = headers(&[
            ("x-forwarded-for", b"192.168.1.5"),
            ("x-forwarded-for", b"203.0.113.9"),
        ]);
        assert_eq!(
            client_class(&trusting_loopback(), addr("127.0.0.1:1"), &swapped),
            ClientClass::Remote
        );
    }

    /// A line that is not UTF-8 is a malformed entry, so `Remote`, not "no header".
    #[test]
    fn a_non_utf8_line_is_malformed_not_absent() {
        let h = headers(&[("x-forwarded-for", b"\xff")]);
        assert_eq!(
            client_class(&trusting_loopback(), addr("127.0.0.1:1"), &h),
            ClientClass::Remote
        );
    }

    /// Only a bounded number of lines is looked at, and a flood of them is `Remote` whatever the
    /// lines say (SEC-2).
    #[test]
    fn a_flood_of_lines_is_remote_and_bounded() {
        let mut h = HeaderMap::new();
        for _ in 0..200 {
            h.append("x-forwarded-for", HeaderValue::from_static("192.168.1.5"));
        }
        assert_eq!(
            client_class(&trusting_loopback(), addr("127.0.0.1:1"), &h),
            ClientClass::Remote
        );
    }
}
