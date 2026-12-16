//! The server side: the TLS 1.3 server config of ADR 0009 section 8.5 and ADR 0016, a reloadable handle and the acceptor.

use std::fmt;
use std::sync::{Arc, PoisonError, RwLock};

use rustls::ServerConfig;
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::stream::TlsStream;
use crate::{ServerIdentity, TlsHandshakeError, TlsPolicyError};

/// The ALPN protocols, in preference order (ADR 0009 section 8.5).
const ALPN: [&[u8]; 2] = [b"h2", b"http/1.1"];

/// The shared server rules, in one place: TLS 1.3 only, ALPN `h2` then `http/1.1`, no client authentication and
/// `max_early_data_size` 0 (no 0-RTT), over the shared provider and its group list. `versions` is the protocol
/// version list; production code passes TLS 1.3 only (`server_config`), the TLS 1.2 impostor of the probe tests
/// passes TLS 1.2.
fn build_config(
    resolver: Arc<dyn ResolvesServerCert>,
    versions: &[&'static rustls::SupportedProtocolVersion],
) -> Result<ServerConfig, TlsPolicyError> {
    let mut config = ServerConfig::builder_with_provider(crate::provider::provider())
        .with_protocol_versions(versions)
        .map_err(|e| TlsPolicyError::Config {
            cause: e.to_string(),
        })?
        .with_no_client_auth()
        .with_cert_resolver(resolver);
    config.alpn_protocols = ALPN.iter().map(|p| p.to_vec()).collect();
    config.max_early_data_size = 0;
    Ok(config)
}

/// The production server config: TLS 1.3 only.
pub(crate) fn server_config(
    resolver: Arc<dyn ResolvesServerCert>,
) -> Result<ServerConfig, TlsPolicyError> {
    build_config(resolver, &[&rustls::version::TLS13])
}

/// A TLS 1.2-only variant of the server config, for the tests that show the probe refuses TLS 1.2.
#[cfg(any(test, feature = "testing"))]
pub(crate) fn tls12_only_server_config(
    resolver: Arc<dyn ResolvesServerCert>,
) -> Result<ServerConfig, TlsPolicyError> {
    build_config(resolver, &[&rustls::version::TLS12])
}

/// Presents whichever identity is current; [`ServerTlsConfig::reload`] swaps it for later connections.
struct SwappableResolver {
    current: RwLock<Arc<CertifiedKey>>,
}

impl SwappableResolver {
    fn get(&self) -> Arc<CertifiedKey> {
        // A poisoned lock still holds a whole `Arc` (the writer only replaces it), so keep serving it.
        Arc::clone(&self.current.read().unwrap_or_else(PoisonError::into_inner))
    }
}

impl fmt::Debug for SwappableResolver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SwappableResolver").finish_non_exhaustive()
    }
}

impl ResolvesServerCert for SwappableResolver {
    fn resolve(&self, _client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.get())
    }
}

/// The server TLS config handle: the shared policy over a swappable identity (the reload of ADR 0009 section 8.6,
/// wired by #295). Cloning shares the identity, so every acceptor made from it sees a reload.
#[derive(Clone)]
pub struct ServerTlsConfig {
    resolver: Arc<SwappableResolver>,
    config: Arc<ServerConfig>,
}

impl ServerTlsConfig {
    /// Build the config around an identity.
    ///
    /// # Errors
    /// [`TlsPolicyError::Config`] if rustls refuses to build the config (not expected: the policy is fixed).
    pub fn new(identity: &ServerIdentity) -> Result<Self, TlsPolicyError> {
        let resolver = Arc::new(SwappableResolver {
            current: RwLock::new(Arc::clone(&identity.certified)),
        });
        let shared: Arc<dyn ResolvesServerCert> = resolver.clone();
        let config = Arc::new(server_config(shared)?);
        Ok(Self { resolver, config })
    }

    /// Replace the identity presented to new connections. A connection keeps the identity it started with once the
    /// server has sent its first flight; a reload during a `HelloRetryRequest` exchange applies to that connection,
    /// because rustls resolves the identity again on the second `ClientHello` (the handshake stays consistent: the
    /// signature is made with the key of the certificate sent).
    pub fn reload(&self, identity: &ServerIdentity) {
        *self
            .resolver
            .current
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Arc::clone(&identity.certified);
    }

    /// An acceptor over this config.
    #[must_use]
    pub fn acceptor(&self) -> TlsAcceptor {
        TlsAcceptor {
            inner: tokio_rustls::TlsAcceptor::from(Arc::clone(&self.config)),
        }
    }

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn rustls_config(&self) -> Arc<ServerConfig> {
        Arc::clone(&self.config)
    }

    /// A handle over `identity` that speaks TLS 1.2 only, with the other production rules (tests only: it is how a
    /// TLS 1.3-only client or probe is shown to refuse a TLS 1.2 server).
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn tls12_only_with_identity(
        identity: &ServerIdentity,
    ) -> Result<Self, TlsPolicyError> {
        let resolver = Arc::new(SwappableResolver {
            current: RwLock::new(Arc::clone(&identity.certified)),
        });
        let dynamic: Arc<dyn ResolvesServerCert> = resolver.clone();
        let config = Arc::new(tls12_only_server_config(dynamic)?);
        Ok(Self { resolver, config })
    }
}

impl fmt::Debug for ServerTlsConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerTlsConfig").finish_non_exhaustive()
    }
}

/// How much plaintext the TLS layer of an accepted connection buffers before a write waits for the
/// peer to take what is already encrypted (#704).
///
/// Without a limit rustls takes a whole write (a 400 KiB HTTP/2 send buffer, a clip) into memory
/// at once, and anything queued behind it, such as an HTTP/2 keep-alive `PING`, is not even handed to the socket
/// until a slow reader has drained it. 16 KiB is one maximal TLS record: the smallest limit that
/// still fills a record, so throughput is unchanged while the queue under the application stays
/// short. It bounds the buffer of this layer only; the kernel's socket buffers lie beneath it.
pub(crate) const SEND_BUFFER_LIMIT: usize = 16 * 1024;

/// Accepts TLS connections over any stream the caller passes in (the caller owns the socket).
#[derive(Clone)]
pub struct TlsAcceptor {
    inner: tokio_rustls::TlsAcceptor,
}

impl TlsAcceptor {
    /// Run the server handshake over `stream` and return the opaque TLS stream. Logs one `debug` event with the
    /// negotiated group (never key material, SEC-6). The accepted stream buffers at most
    /// `SEND_BUFFER_LIMIT` (16 KiB) of outgoing plaintext: a write waits for the peer beyond it.
    ///
    /// # Errors
    /// A [`TlsHandshakeError`] naming the cause: no group in common, a refusal, or a transport failure.
    pub async fn accept<S>(&self, stream: S) -> Result<TlsStream<S>, TlsHandshakeError>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let mut accepted = self
            .inner
            .accept(stream)
            .await
            .map_err(|e| crate::classify::from_io(&e))?;
        accepted
            .get_mut()
            .1
            .set_buffer_limit(Some(SEND_BUFFER_LIMIT));
        let stream = TlsStream::new(tokio_rustls::TlsStream::Server(accepted));
        tracing::debug!(kx_group = ?stream.negotiated_group(), "tls handshake complete");
        Ok(stream)
    }
}

impl fmt::Debug for TlsAcceptor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsAcceptor").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use rustls::client::ResolvesClientCert;
    use rustls::pki_types::ServerName;
    use rustls::server::{ClientHello, ResolvesServerCert};
    use rustls::sign::CertifiedKey;
    use rustls::{ClientConfig, SignatureScheme};

    use super::{ServerTlsConfig, server_config};
    use crate::ServerIdentity;

    #[derive(Debug)]
    struct NoCert;
    impl ResolvesServerCert for NoCert {
        fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
            None
        }
    }

    // The explicit `max_early_data_size = 0` guards a future change of rustls's default: today the default is 0 too, so
    // deleting the line is an equivalent mutant, and this test pins the value rather than the line.
    #[test]
    fn server_config_has_no_early_data() {
        let config = server_config(Arc::new(NoCert)).unwrap();
        assert_eq!(config.max_early_data_size, 0);
    }

    #[test]
    fn server_config_alpn_is_h2_then_http11() {
        let config = server_config(Arc::new(NoCert)).unwrap();
        assert_eq!(
            config.alpn_protocols,
            vec![b"h2".to_vec(), b"http/1.1".to_vec()]
        );
    }

    /// A client certificate resolver that records whether the server asked for a certificate at all.
    #[derive(Debug, Default)]
    struct Recording(AtomicBool);
    impl ResolvesClientCert for Recording {
        fn resolve(
            &self,
            _root_hint_subjects: &[&[u8]],
            _sigschemes: &[SignatureScheme],
        ) -> Option<Arc<CertifiedKey>> {
            self.0.store(true, Ordering::SeqCst);
            None
        }
        fn has_certs(&self) -> bool {
            true
        }
    }

    #[test]
    fn server_never_sends_a_certificate_request() {
        let ca_key = rcgen::KeyPair::generate().unwrap();
        let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca_pem = ca_params.self_signed(&ca_key).unwrap().pem();
        let issuer = rcgen::Issuer::new(ca_params, ca_key);
        let leaf_key = rcgen::KeyPair::generate().unwrap();
        let leaf = rcgen::CertificateParams::new(vec!["nvr.example.test".to_owned()])
            .unwrap()
            .signed_by(&leaf_key, &issuer)
            .unwrap();
        let identity =
            ServerIdentity::from_pem(leaf.pem().as_bytes(), leaf_key.serialize_pem().as_bytes())
                .unwrap();
        let server = ServerTlsConfig::new(&identity).unwrap();

        let mut roots = rustls::RootCertStore::empty();
        for cert in crate::identity::parse_certificates(ca_pem.as_bytes()).unwrap() {
            roots.add(cert).unwrap();
        }
        let recording = Arc::new(Recording::default());
        let client = ClientConfig::builder_with_provider(crate::provider::provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_root_certificates(roots)
            .with_client_cert_resolver(recording.clone());
        let name = ServerName::try_from("nvr.example.test".to_owned()).unwrap();
        crate::testing::pump(&Arc::new(client), &name, &server).unwrap();
        // The resolver is consulted only when the server sends a CertificateRequest.
        assert!(
            !recording.0.load(Ordering::SeqCst),
            "the server asked for a client certificate"
        );
    }
}
