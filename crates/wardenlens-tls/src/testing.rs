//! Helpers for tests, behind the `testing` cargo feature (dev-dependency use only: `cargo tree -e features -p
//! wardenlens-cli --edges normal` must not show it). They let another crate's tests drive handshakes without naming
//! rustls: certificates come in as PEM bytes (generate them at test time, never commit them), results come out as
//! this crate's own types.
//!
//! Clients: [`TestClient`] has one constructor per ADR 0016 helper (hybrid-first, X25519-only, secp256r1-only,
//! pure `MLKEM768`, hybrid-first with an X25519-only share and a flight counter, TLS 1.2-only, a leaf used as the
//! trust anchor, a wrong server name). Servers: [`impostor_server`] and [`tls12_only_server`]. Handshakes are
//! in-memory ([`TestClient::handshake`], [`probe_handshake`]) or over a stream ([`TestClient::connect`]).

use std::fmt;
use std::io::Cursor;
use std::net::IpAddr;
use std::sync::Arc;

use rustls::client::{
    ClientSessionMemoryCache, ClientSessionStore, Resumption, Tls12ClientSessionValue,
    Tls13ClientSessionValue,
};
use rustls::crypto::aws_lc_rs::kx_group;
use rustls::crypto::{CryptoProvider, SupportedKxGroup};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, NamedGroup, RootCertStore, ServerConnection};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::identity::parse_certificates;
use crate::stream::TlsStream;
use crate::{
    KxGroup, ServerIdentity, ServerTlsConfig, TlsConnector, TlsHandshakeError, TlsPolicyError,
};

/// The `HelloRetryRequest` marker: the fixed `random` of RFC 8446 section 4.1.3 in a `ServerHello`.
const HELLO_RETRY_REQUEST_RANDOM: [u8; 32] = [
    0xCF, 0x21, 0xAD, 0x74, 0xE5, 0x9A, 0x61, 0x11, 0xBE, 0x1D, 0x8C, 0x02, 0x1E, 0x65, 0xB8, 0x91,
    0xC2, 0xA2, 0x11, 0x16, 0x7A, 0xBB, 0x8C, 0x5E, 0x07, 0x9E, 0x09, 0xE2, 0xC8, 0xA8, 0x33, 0x9C,
];

/// The most message exchanges an in-memory handshake may take before it is declared stuck (a handshake needs 2 or 3).
const MAX_ROUNDS: usize = 20;

/// Which end of a connection reported an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// The client end.
    Client,
    /// The server end.
    Server,
}

/// An in-memory handshake failed.
#[derive(Debug, PartialEq, Eq)]
pub struct TestHandshakeError {
    /// The end that detected the failure first.
    pub side: Side,
    /// The typed cause.
    pub error: TlsHandshakeError,
}

impl fmt::Display for TestHandshakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} side: {}", self.side, self.error)
    }
}

impl std::error::Error for TestHandshakeError {}

/// What a completed in-memory handshake negotiated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandshakeReport {
    /// The group the client reports.
    pub client_group: Option<KxGroup>,
    /// The group the server reports.
    pub server_group: Option<KxGroup>,
    /// The ALPN protocol the client reports.
    pub client_alpn: Option<Vec<u8>>,
    /// The ALPN protocol the server reports.
    pub server_alpn: Option<Vec<u8>>,
    /// Client-to-server write batches: 2 without a `HelloRetryRequest`, 3 with one.
    pub client_flights: usize,
    /// Whether the server's flights carried a `HelloRetryRequest`.
    pub hello_retry_request: bool,
    /// Whether the negotiated protocol version is TLS 1.3.
    pub tls13: bool,
    /// Whether the client resumed an earlier session (no certificate verification happened on this handshake).
    pub resumed: bool,
    /// The DER of the end-entity certificate the server presented, as the client saw it.
    pub server_leaf_der: Option<Vec<u8>>,
    /// The server name the server saw in the `ClientHello` (`None` when no SNI was sent, as for an IP address).
    pub server_name_seen: Option<String>,
}

/// A client session store that always predicts `X25519`, as a client whose key-share prediction went wrong
/// (RUSTSEC-2026-0349's situation) or a key-share-predicting client: it sends an `X25519` share only.
#[derive(Debug)]
struct PredictX25519(ClientSessionMemoryCache);

impl ClientSessionStore for PredictX25519 {
    fn set_kx_hint(&self, name: ServerName<'static>, group: NamedGroup) {
        self.0.set_kx_hint(name, group);
    }
    fn kx_hint(&self, _name: &ServerName<'_>) -> Option<NamedGroup> {
        Some(NamedGroup::X25519)
    }
    fn set_tls12_session(&self, name: ServerName<'static>, value: Tls12ClientSessionValue) {
        self.0.set_tls12_session(name, value);
    }
    fn tls12_session(&self, name: &ServerName<'_>) -> Option<Tls12ClientSessionValue> {
        self.0.tls12_session(name)
    }
    fn remove_tls12_session(&self, name: &ServerName<'static>) {
        self.0.remove_tls12_session(name);
    }
    fn insert_tls13_ticket(&self, name: ServerName<'static>, value: Tls13ClientSessionValue) {
        self.0.insert_tls13_ticket(name, value);
    }
    fn take_tls13_ticket(&self, name: &ServerName<'static>) -> Option<Tls13ClientSessionValue> {
        self.0.take_tls13_ticket(name)
    }
}

/// A test client over a certificate trust anchor. Build it with one of the constructors, optionally change the
/// server name or the ALPN list, then run [`handshake`](Self::handshake) or [`connect`](Self::connect).
#[derive(Clone)]
pub struct TestClient {
    config: Arc<ClientConfig>,
    name: ServerName<'static>,
}

impl TestClient {
    fn build(
        trust_pem: &[u8],
        server_name: &str,
        groups: &[&'static dyn SupportedKxGroup],
        versions: &[&'static rustls::SupportedProtocolVersion],
        predict_x25519: bool,
    ) -> Result<Self, TlsPolicyError> {
        let mut roots = RootCertStore::empty();
        for cert in parse_certificates(trust_pem)? {
            roots
                .add(cert)
                .map_err(|e| TlsPolicyError::BadTrustAnchor {
                    cause: e.to_string(),
                })?;
        }
        let mut provider: CryptoProvider = (*crate::provider::provider()).clone();
        provider.kx_groups = groups.to_vec();
        let mut config = ClientConfig::builder_with_provider(Arc::new(provider))
            .with_protocol_versions(versions)
            .map_err(|e| TlsPolicyError::Config {
                cause: e.to_string(),
            })?
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        if predict_x25519 {
            config.resumption =
                Resumption::store(Arc::new(PredictX25519(ClientSessionMemoryCache::new(8))));
        }
        let name = ServerName::try_from(server_name.to_owned())
            .map_err(|_| TlsPolicyError::BadServerName)?;
        Ok(Self {
            config: Arc::new(config),
            name,
        })
    }

    fn policy(
        trust_pem: &[u8],
        server_name: &str,
        groups: &[&'static dyn SupportedKxGroup],
    ) -> Result<Self, TlsPolicyError> {
        Self::build(
            trust_pem,
            server_name,
            groups,
            &[&rustls::version::TLS13],
            false,
        )
    }

    /// A client that offers the whole policy list, the hybrid first (what a browser does).
    ///
    /// # Errors
    /// A [`TlsPolicyError`] if the trust anchor or the server name is unusable.
    pub fn hybrid_first(trust_pem: &[u8], server_name: &str) -> Result<Self, TlsPolicyError> {
        Self::policy(trust_pem, server_name, &policy_groups())
    }

    /// A client that offers only `X25519`.
    ///
    /// # Errors
    /// A [`TlsPolicyError`] if the trust anchor or the server name is unusable.
    pub fn x25519_only(trust_pem: &[u8], server_name: &str) -> Result<Self, TlsPolicyError> {
        Self::policy(trust_pem, server_name, &[kx_group::X25519])
    }

    /// A client that offers only `secp256r1`.
    ///
    /// # Errors
    /// A [`TlsPolicyError`] if the trust anchor or the server name is unusable.
    pub fn secp256r1_only(trust_pem: &[u8], server_name: &str) -> Result<Self, TlsPolicyError> {
        Self::policy(trust_pem, server_name, &[kx_group::SECP256R1])
    }

    /// A client that offers only the pure `MLKEM768` (not in the policy list: a server refuses it).
    ///
    /// # Errors
    /// A [`TlsPolicyError`] if the trust anchor or the server name is unusable.
    pub fn pure_mlkem768(trust_pem: &[u8], server_name: &str) -> Result<Self, TlsPolicyError> {
        Self::policy(trust_pem, server_name, &[kx_group::MLKEM768])
    }

    /// A client that lists the hybrid first but sends only an `X25519` key share (a custom `kx_hint`), so a server
    /// that follows the client's order must send a `HelloRetryRequest` (ADR 0016 Decision 8.5). The report's
    /// `client_flights` counts the retry.
    ///
    /// # Errors
    /// A [`TlsPolicyError`] if the trust anchor or the server name is unusable.
    pub fn hybrid_first_x25519_share(
        trust_pem: &[u8],
        server_name: &str,
    ) -> Result<Self, TlsPolicyError> {
        Self::build(
            trust_pem,
            server_name,
            &policy_groups(),
            &[&rustls::version::TLS13],
            true,
        )
    }

    /// A client that lists `X25519` before the hybrid (the control of 8.5: it stays classical).
    ///
    /// # Errors
    /// A [`TlsPolicyError`] if the trust anchor or the server name is unusable.
    pub fn x25519_first(trust_pem: &[u8], server_name: &str) -> Result<Self, TlsPolicyError> {
        Self::policy(
            trust_pem,
            server_name,
            &[kx_group::X25519, kx_group::X25519MLKEM768],
        )
    }

    /// A client that speaks TLS 1.2 only (a TLS 1.3-only server refuses it).
    ///
    /// # Errors
    /// A [`TlsPolicyError`] if the trust anchor or the server name is unusable.
    pub fn tls12_only(trust_pem: &[u8], server_name: &str) -> Result<Self, TlsPolicyError> {
        Self::build(
            trust_pem,
            server_name,
            &policy_groups(),
            &[&rustls::version::TLS12],
            false,
        )
    }

    /// A client that trusts the server's own leaf as its trust anchor (a leaf is not a CA: the handshake is refused
    /// with an issuer error).
    ///
    /// # Errors
    /// A [`TlsPolicyError`] if the certificate or the server name is unusable.
    pub fn leaf_as_trust_anchor(
        leaf_pem: &[u8],
        server_name: &str,
    ) -> Result<Self, TlsPolicyError> {
        Self::policy(leaf_pem, server_name, &policy_groups())
    }

    /// The same client with another server name (a wrong-name client: the handshake is refused).
    ///
    /// # Errors
    /// [`TlsPolicyError::BadServerName`] if `server_name` is not a DNS name or an IP address.
    pub fn with_server_name(mut self, server_name: &str) -> Result<Self, TlsPolicyError> {
        self.name = ServerName::try_from(server_name.to_owned())
            .map_err(|_| TlsPolicyError::BadServerName)?;
        Ok(self)
    }

    /// The same client offering these ALPN protocols, in order (the default is `h2`, `http/1.1`).
    #[must_use]
    pub fn with_alpn(mut self, protocols: &[&[u8]]) -> Self {
        Arc::make_mut(&mut self.config).alpn_protocols =
            protocols.iter().map(|p| p.to_vec()).collect();
        self
    }

    /// Run an in-memory handshake against `server` (no sockets).
    ///
    /// # Errors
    /// A [`TestHandshakeError`] naming the failing end and the typed cause.
    pub fn handshake(
        &self,
        server: &ServerTlsConfig,
    ) -> Result<HandshakeReport, TestHandshakeError> {
        pump(&self.config, &self.name, server)
    }

    /// Run the client handshake over `stream` against a peer (an [`TlsAcceptor`](crate::TlsAcceptor) on the other end).
    ///
    /// # Errors
    /// A [`TlsHandshakeError`] naming the cause.
    pub async fn connect<S>(&self, stream: S) -> Result<TlsStream<S>, TlsHandshakeError>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let connector = tokio_rustls::TlsConnector::from(Arc::clone(&self.config));
        let connected = connector
            .connect(self.name.clone(), stream)
            .await
            .map_err(|e| crate::classify::from_io(&e))?;
        Ok(TlsStream::new(tokio_rustls::TlsStream::Client(connected)))
    }
}

impl fmt::Debug for TestClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestClient").finish_non_exhaustive()
    }
}

fn policy_groups() -> Vec<&'static dyn SupportedKxGroup> {
    crate::provider::provider().kx_groups.clone()
}

/// A server that presents `cert_pem`'s chain but signs with `other_key_pem`, a key that does **not** belong to the
/// leaf: it holds the public certificate and not the private key. The key-to-leaf check of
/// [`ServerIdentity::from_pem`] is skipped on purpose. The health probe must refuse it (`BadSignature`).
///
/// # Errors
/// A [`TlsPolicyError`] if either PEM is unusable.
pub fn impostor_server(
    cert_pem: &[u8],
    other_key_pem: &[u8],
) -> Result<ServerTlsConfig, TlsPolicyError> {
    ServerTlsConfig::new(&ServerIdentity::from_pem_unchecked(
        cert_pem,
        other_key_pem,
    )?)
}

/// A server with the production rules except that it speaks TLS 1.2 only (the key-to-leaf check is skipped, so it
/// also serves as the TLS 1.2 impostor). A client or probe offering TLS 1.3 only must refuse it.
///
/// # Errors
/// A [`TlsPolicyError`] if either PEM is unusable.
pub fn tls12_only_server(
    cert_pem: &[u8],
    key_pem: &[u8],
) -> Result<ServerTlsConfig, TlsPolicyError> {
    ServerTlsConfig::tls12_only_with_identity(&ServerIdentity::from_pem_unchecked(
        cert_pem, key_pem,
    )?)
}

/// Run an in-memory handshake between the health probe's `connector` and `server`, the probe addressing `address`.
///
/// # Errors
/// A [`TestHandshakeError`] naming the failing end and the typed cause.
pub fn probe_handshake(
    connector: &TlsConnector,
    server: &ServerTlsConfig,
    address: IpAddr,
) -> Result<HandshakeReport, TestHandshakeError> {
    pump(
        &connector.rustls_config(),
        &crate::probe::server_name_for(address),
        server,
    )
}

fn refused(side: Side, cause: &str) -> TestHandshakeError {
    TestHandshakeError {
        side,
        error: TlsHandshakeError::Refused {
            cause: cause.to_owned(),
        },
    }
}

fn io_failed(side: Side, error: &std::io::Error) -> TestHandshakeError {
    TestHandshakeError {
        side,
        error: TlsHandshakeError::Transport {
            kind: error.kind(),
            cause: error.to_string(),
        },
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Pump bytes between a client and a server connection through buffers until both finish or one fails.
pub(crate) fn pump(
    client_config: &Arc<ClientConfig>,
    name: &ServerName<'static>,
    server: &ServerTlsConfig,
) -> Result<HandshakeReport, TestHandshakeError> {
    let mut client =
        ClientConnection::new(Arc::clone(client_config), name.clone()).map_err(|e| {
            TestHandshakeError {
                side: Side::Client,
                error: crate::classify::from_rustls(&e),
            }
        })?;
    let mut srv =
        ServerConnection::new(server.rustls_config()).map_err(|e| TestHandshakeError {
            side: Side::Server,
            error: crate::classify::from_rustls(&e),
        })?;
    let (mut flights, mut hello_retry_request) = (0_usize, false);
    for _ in 0..MAX_ROUNDS {
        let mut to_server = Vec::new();
        while client.wants_write() {
            client
                .write_tls(&mut to_server)
                .map_err(|e| io_failed(Side::Client, &e))?;
        }
        if !to_server.is_empty() {
            flights = flights.saturating_add(1);
            srv.read_tls(&mut Cursor::new(to_server))
                .map_err(|e| io_failed(Side::Server, &e))?;
            srv.process_new_packets().map_err(|e| TestHandshakeError {
                side: Side::Server,
                error: crate::classify::from_rustls(&e),
            })?;
        }
        let mut to_client = Vec::new();
        while srv.wants_write() {
            srv.write_tls(&mut to_client)
                .map_err(|e| io_failed(Side::Server, &e))?;
        }
        if contains(&to_client, &HELLO_RETRY_REQUEST_RANDOM) {
            hello_retry_request = true;
        }
        if !to_client.is_empty() {
            client
                .read_tls(&mut Cursor::new(to_client))
                .map_err(|e| io_failed(Side::Client, &e))?;
            client
                .process_new_packets()
                .map_err(|e| TestHandshakeError {
                    side: Side::Client,
                    error: crate::classify::from_rustls(&e),
                })?;
        }
        if !client.is_handshaking() && !srv.is_handshaking() {
            return Ok(HandshakeReport {
                client_group: client
                    .negotiated_key_exchange_group()
                    .map(|g| KxGroup::from_named(g.name())),
                server_group: srv
                    .negotiated_key_exchange_group()
                    .map(|g| KxGroup::from_named(g.name())),
                client_alpn: client.alpn_protocol().map(<[u8]>::to_vec),
                server_alpn: srv.alpn_protocol().map(<[u8]>::to_vec),
                client_flights: flights,
                hello_retry_request,
                resumed: client.handshake_kind() == Some(rustls::HandshakeKind::Resumed),
                tls13: client.protocol_version() == Some(rustls::ProtocolVersion::TLSv1_3),
                server_leaf_der: client
                    .peer_certificates()
                    .and_then(<[_]>::first)
                    .map(|c| c.as_ref().to_vec()),
                server_name_seen: srv.server_name().map(str::to_owned),
            });
        }
    }
    Err(refused(Side::Client, "the handshake made no progress"))
}
