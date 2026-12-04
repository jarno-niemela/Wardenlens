//! The health probe's connector (ADR 0016 section 4a): the server must present exactly the pinned leaf and prove it
//! holds the leaf's key. TLS 1.3 only, ALPN `http/1.1`, the shared group list. It is not a non-verifying client:
//! the name, chain, validity period and EKU checks are skipped, the handshake signature is not.

use std::fmt;
use std::net::IpAddr;
use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{WebPkiSupportedAlgorithms, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, PeerIncompatible};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::stream::TlsStream;
use crate::{ExpectedLeaf, TlsHandshakeError, TlsPolicyError};

/// Accepts a server only if its end-entity certificate is byte-equal to the pinned one and its TLS 1.3 handshake
/// signature verifies under that certificate's key.
struct PinnedLeafVerifier {
    leaf: CertificateDer<'static>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl fmt::Debug for PinnedLeafVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PinnedLeafVerifier").finish_non_exhaustive()
    }
}

impl ServerCertVerifier for PinnedLeafVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if end_entity.as_ref() == self.leaf.as_ref() {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        // The connector offers TLS 1.3 only, so this is unreachable on a conforming path; refuse rather than assert.
        Err(rustls::Error::PeerIncompatible(
            PeerIncompatible::Tls12NotOffered,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

/// An outbound TLS connector. Opaque: built by a constructor of this crate ([`pinned_probe_connector`] today; the
/// vendor clients of #498 add theirs), used with any `AsyncRead + AsyncWrite + Unpin` stream.
#[derive(Clone)]
pub struct TlsConnector {
    config: Arc<ClientConfig>,
}

/// Build the health probe's connector, pinned to `expected_leaf`.
///
/// # Errors
/// [`TlsPolicyError::Config`] if rustls refuses to build the config (not expected: the policy is fixed).
pub fn pinned_probe_connector(
    expected_leaf: &ExpectedLeaf,
) -> Result<TlsConnector, TlsPolicyError> {
    let provider = crate::provider::provider();
    let verifier = PinnedLeafVerifier {
        leaf: expected_leaf.der.clone(),
        algorithms: provider.signature_verification_algorithms,
    };
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| TlsPolicyError::Config {
            cause: e.to_string(),
        })?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    // A resumed TLS 1.3 session skips certificate verification, so a reused connector would skip the pin after its
    // first probe (a server that rotated to another leaf would still be accepted). Every probe does a full handshake.
    config.resumption = rustls::client::Resumption::disabled();
    Ok(TlsConnector {
        config: Arc::new(config),
    })
}

/// The name a client sends for an address: the literal IP (rustls sends no SNI for an IP).
pub(crate) fn server_name_for(address: IpAddr) -> ServerName<'static> {
    ServerName::IpAddress(address.into())
}

impl TlsConnector {
    /// Run the client handshake over `stream`, whose peer is at `address`. Logs one `debug` event with the negotiated
    /// group (never key material, SEC-6).
    ///
    /// # Errors
    /// A [`TlsHandshakeError`] naming the cause: a different leaf than the pinned one
    /// ([`PinnedLeafMismatch`](TlsHandshakeError::PinnedLeafMismatch)), a leaf without its key
    /// ([`BadSignature`](TlsHandshakeError::BadSignature)), another refusal, or a transport failure.
    pub async fn connect<S>(
        &self,
        address: IpAddr,
        stream: S,
    ) -> Result<TlsStream<S>, TlsHandshakeError>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let connector = tokio_rustls::TlsConnector::from(Arc::clone(&self.config));
        let connected = connector
            .connect(server_name_for(address), stream)
            .await
            .map_err(|e| crate::classify::from_io(&e))?;
        let stream = TlsStream::new(tokio_rustls::TlsStream::Client(connected));
        tracing::debug!(kx_group = ?stream.negotiated_group(), "tls handshake complete");
        Ok(stream)
    }

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn rustls_config(&self) -> Arc<ClientConfig> {
        Arc::clone(&self.config)
    }
}

impl fmt::Debug for TlsConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsConnector").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    use super::server_name_for;

    #[test]
    fn server_name_is_the_literal_ip_of_the_address_probed() {
        // ADR 0016 section 4a: the name is the literal IP, whatever the bind address (loopback, wildcard probed through
        // loopback, or a specific LAN address), so no name has to match the certificate.
        let cases = [
            (IpAddr::V4(Ipv4Addr::LOCALHOST), "127.0.0.1"),
            (IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2)), "127.0.0.2"),
            (IpAddr::V4(Ipv4Addr::new(192, 0, 2, 7)), "192.0.2.7"),
            (IpAddr::V6(Ipv6Addr::LOCALHOST), "::1"),
        ];
        for (address, text) in cases {
            let name = server_name_for(address);
            assert_eq!(name.to_str(), text);
            assert!(
                matches!(name, rustls::pki_types::ServerName::IpAddress(_)),
                "{text} must stay an IP name, not a DNS name"
            );
        }
    }
}
