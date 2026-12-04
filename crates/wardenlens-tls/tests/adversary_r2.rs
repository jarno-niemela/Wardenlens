//! Adversarial tests (PR #510, round 2): the error typing and PEM mapping added in round 2.
#![cfg(feature = "testing")]
#![expect(clippy::unwrap_used, reason = "test code")]

use std::net::{IpAddr, Ipv4Addr};

use rcgen::{CertificateParams, KeyPair};
use wardenlens_tls::testing::{impostor_server, probe_handshake};
use wardenlens_tls::{
    ExpectedLeaf, ServerIdentity, TlsHandshakeError, TlsPolicyError, pinned_probe_connector,
};

const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

fn self_signed(alg: &'static rcgen::SignatureAlgorithm) -> (String, String) {
    let key = KeyPair::generate_for(alg).unwrap();
    let cert = CertificateParams::new(vec!["nvr.example.test".to_owned()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    (cert.pem(), key.serialize_pem())
}

fn impostor_error(
    leaf_alg: &'static rcgen::SignatureAlgorithm,
    key_alg: &'static rcgen::SignatureAlgorithm,
) -> TlsHandshakeError {
    let (cert, _) = self_signed(leaf_alg);
    let other = KeyPair::generate_for(key_alg).unwrap().serialize_pem();
    let impostor = impostor_server(cert.as_bytes(), other.as_bytes()).unwrap();
    let connector =
        pinned_probe_connector(&ExpectedLeaf::from_pem(cert.as_bytes()).unwrap()).unwrap();
    probe_handshake(&connector, &impostor, LOOPBACK)
        .unwrap_err()
        .error
}

#[test]
fn an_impostor_signing_with_an_rsa_key_over_an_ecdsa_leaf_is_bad_signature() {
    assert_eq!(
        impostor_error(&rcgen::PKCS_ECDSA_P256_SHA256, &rcgen::PKCS_RSA_SHA256),
        TlsHandshakeError::BadSignature
    );
}

#[test]
fn an_impostor_signing_with_an_ecdsa_key_over_an_rsa_leaf_is_bad_signature() {
    assert_eq!(
        impostor_error(&rcgen::PKCS_RSA_SHA256, &rcgen::PKCS_ECDSA_P256_SHA256),
        TlsHandshakeError::BadSignature
    );
}

#[test]
fn an_impostor_signing_with_an_ecdsa_key_over_an_ed25519_leaf_is_bad_signature() {
    assert_eq!(
        impostor_error(&rcgen::PKCS_ED25519, &rcgen::PKCS_ECDSA_P256_SHA256),
        TlsHandshakeError::BadSignature
    );
}

/// The legacy OpenSSL encrypted key (`openssl genrsa -aes128`): a `Proc-Type` and a `DEK-Info` header inside a
/// `RSA PRIVATE KEY` block.
#[test]
fn a_legacy_encrypted_rsa_key_is_encrypted_private_key() {
    let (cert, _) = self_signed(&rcgen::PKCS_ECDSA_P256_SHA256);
    for eol in ["\n", "\r\n"] {
        let key = [
            "-----BEGIN RSA PRIVATE KEY-----",
            "Proc-Type: 4,ENCRYPTED",
            "DEK-Info: AES-128-CBC,5A0F3C9E2B7D41A68E0C1B2D3F4A5B6C",
            "",
            "kq1c2Zq6mGx4R0Hn1Yb8vT3lQw9pE2sJ7uK5fD0aC4hB6iN8oM1rS3tU5vW7xY9z",
            "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789+/AbCdEfGhIjKlMnOpQrStUvWxYz",
            "-----END RSA PRIVATE KEY-----",
            "",
        ]
        .join(eol);
        assert_eq!(
            ServerIdentity::from_pem(cert.as_bytes(), key.as_bytes()).unwrap_err(),
            TlsPolicyError::EncryptedPrivateKey,
            "{eol:?}"
        );
    }
}

/// A key file that holds the certificate as well as an encrypted PKCS#8 key (a combined PEM).
#[test]
fn an_encrypted_pkcs8_key_next_to_a_certificate_is_encrypted_private_key() {
    let (cert, _) = self_signed(&rcgen::PKCS_ECDSA_P256_SHA256);
    let key = format!(
        "{cert}-----BEGIN ENCRYPTED PRIVATE KEY-----\nMIIBszBdBgkqhkiG9w0BBQ0wUDAvBgkqhkiG9w0BBQwwIgQQ\n-----END ENCRYPTED PRIVATE KEY-----\n"
    );
    assert_eq!(
        ServerIdentity::from_pem(cert.as_bytes(), key.as_bytes()).unwrap_err(),
        TlsPolicyError::EncryptedPrivateKey
    );
}

/// A well-formed PEM block whose DER the provider refuses: the error is `UnsupportedKey`, and its text carries no
/// input bytes (the DER is a run of a recognisable byte so a window of it would show).
#[test]
fn an_unusable_key_der_is_unsupported_key_without_input_bytes() {
    let (cert, _) = self_signed(&rcgen::PKCS_ECDSA_P256_SHA256);
    // 48 bytes of 0x5A, base64 "Wlpa" repeated: not a key in any format.
    let body = "Wlpa".repeat(16);
    for label in ["PRIVATE KEY", "EC PRIVATE KEY", "RSA PRIVATE KEY"] {
        let key = format!("-----BEGIN {label}-----\n{body}\n-----END {label}-----\n");
        let err = ServerIdentity::from_pem(cert.as_bytes(), key.as_bytes()).unwrap_err();
        assert!(
            matches!(err, TlsPolicyError::UnsupportedKey { .. }),
            "{label}: {err:?}"
        );
        for text in [err.to_string(), format!("{err:?}")] {
            assert!(!text.contains("Wlpa"), "{label}: {text}");
            assert!(!text.contains("90, 90, 90"), "{label}: {text}");
        }
    }
}
