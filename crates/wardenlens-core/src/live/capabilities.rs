//! The transport advice of `GET /api/v1/live/capabilities` (ADR 0008 section 8), as pure functions.
//!
//! The server **recommends** a live transport to one connection and the client may follow or not:
//! the advice is [`Transport::Http`] only on an h2 connection from a [`ClientClass::Local`] client,
//! and [`Transport::Ws`] for every plain HTTP/1.1 connection (loopback included, because an h1 page
//! would hit the browser's limit of about six connections per host with a few HTTP tiles) and for
//! every `Remote` client (who may not use HTTP live at all). The HTTP live route admits a client
//! only if [`transports`] lists [`Transport::Http`] for its class, and the capabilities document
//! reports [`recommended`] and [`transports`], so the route and the document cannot drift apart.

use super::ClientClass;

/// `max_concurrent_streams` of an h2 connection (ADR 0008 section 4): fixed, not configurable. The
/// accept loop configures hyper with this value and the capabilities document reports it, so the
/// two are one number.
pub const H2_MAX_CONCURRENT_STREAMS: u32 = 16;

/// The HTTP version of one connection, as far as this decision cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum HttpVersion {
    /// HTTP/1.1, and every version that is not h2 (fail-safe: the WebSocket always works).
    Http11,
    /// HTTP/2: many streams share one connection.
    H2,
}

impl HttpVersion {
    /// The `http_version` value of the capabilities document.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Http11 => "http/1.1",
            Self::H2 => "h2",
        }
    }
}

/// A live video transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Transport {
    /// Fragmented MP4 over a long-lived HTTP response.
    Http,
    /// Fragmented MP4 in WebSocket messages.
    Ws,
}

impl Transport {
    /// The `transports` and `recommended` value of the capabilities document.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Ws => "ws",
        }
    }
}

/// The transport to recommend to a `class` client on a `version` connection.
#[must_use]
pub const fn recommended(class: ClientClass, version: HttpVersion) -> Transport {
    match (class, version) {
        (ClientClass::Local, HttpVersion::H2) => Transport::Http,
        _ => Transport::Ws,
    }
}

/// The transports a `class` client may use, in the order of preference of the document: a `Local`
/// client both, a `Remote` client the WebSocket only (HTTP live answers it `403`).
#[must_use]
pub const fn transports(class: ClientClass) -> &'static [Transport] {
    match class {
        ClientClass::Local => &[Transport::Http, Transport::Ws],
        _ => &[Transport::Ws],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recommended_is_http_only_for_a_local_client_on_h2() {
        let table = [
            (ClientClass::Local, HttpVersion::H2, Transport::Http),
            (ClientClass::Local, HttpVersion::Http11, Transport::Ws),
            (ClientClass::Remote, HttpVersion::H2, Transport::Ws),
            (ClientClass::Remote, HttpVersion::Http11, Transport::Ws),
        ];
        for (class, version, want) in table {
            assert_eq!(recommended(class, version), want, "{class:?} {version:?}");
        }
    }

    #[test]
    fn a_remote_client_is_not_offered_http() {
        assert_eq!(
            transports(ClientClass::Local),
            [Transport::Http, Transport::Ws]
        );
        assert_eq!(transports(ClientClass::Remote), [Transport::Ws]);
    }

    #[test]
    fn the_wire_names_are_the_adr_spellings() {
        assert_eq!(HttpVersion::Http11.as_str(), "http/1.1");
        assert_eq!(HttpVersion::H2.as_str(), "h2");
        assert_eq!(Transport::Http.as_str(), "http");
        assert_eq!(Transport::Ws.as_str(), "ws");
        assert_eq!(H2_MAX_CONCURRENT_STREAMS, 16);
    }
}
