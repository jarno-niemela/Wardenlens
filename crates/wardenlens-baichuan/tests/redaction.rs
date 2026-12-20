//! SEC-6 / ticket criterion: the password, the digests, the nonce and the key never appear in
//! `Debug` or in an error message of any codec type (note 9.5). The secrets are seeded with
//! distinctive values and every rendering is searched for them.

use wardenlens_baichuan::{
    BodyCipher, BodyError, CipherError, EncodeError, Nonce, Protection, Request, ServiceEntry,
    ServiceKind, Session, SetPortsForm, Tag, aes_key, encode_request, parse_nonce_reply,
    password_digest, user_digest,
};

const PASSWORD: &str = "pw-SEED-q7Zx";
const USER: &str = "user-SEED-k3Lm";
const NONCE: &str = "NONCESEED0001zz";

#[test]
fn no_codec_type_shows_a_secret_in_debug_or_error_text() {
    let nonce = Nonce::new(NONCE).unwrap();
    let user = user_digest(USER, &nonce);
    let pass = password_digest(PASSWORD, &nonce);
    let (user_text, pass_text) = (user.as_str().to_owned(), pass.as_str().to_owned());
    let key = aes_key(&nonce, PASSWORD);
    // The key string: first 16 upper-hex characters of MD5("nonce-password"), computed with
    // md5sum, independent of the crate. It is password-equivalent for the session.
    let key_text = "CF5EEC126B8BA32A".to_owned();
    let key_lower = key_text.to_lowercase();
    let session = Session::new(Protection::Aes).with_key(aes_key(&nonce, PASSWORD));
    let login = Request::Login {
        user,
        password: pass,
    };
    let renderings = vec![
        format!("{nonce:?}"),
        format!("{key:?}"),
        format!("{session:?}"),
        format!("{login:?}"),
        format!("{:?}", BodyCipher::Aes(&key)),
        format!("{:?}", Session::new(Protection::Xor)),
    ];
    let secrets = [
        PASSWORD, USER, NONCE, &user_text, &pass_text, &key_text, &key_lower,
    ];
    for r in &renderings {
        for s in secrets {
            assert!(!r.contains(s), "{s} leaked in {r}");
        }
    }
    // Every error variant: Debug and Display.
    let errors: Vec<String> = vec![
        BodyError::InvalidNonce.to_string(),
        parse_nonce_reply(
            format!("<body><Encryption><nonce>{NONCE} bad</nonce></Encryption></body>").as_bytes(),
        )
        .unwrap_err()
        .to_string(),
        format!("{:?}", Nonce::new(&format!("{NONCE} bad")).unwrap_err()),
        CipherError::AesKeyMissing(33).to_string(),
        format!("{:?}", EncodeError::Cipher(CipherError::Aes)),
        EncodeError::from(BodyError::ServerPortNotWritable).to_string(),
        encode_request(
            &Request::SetPorts {
                entry: ServiceEntry {
                    service: ServiceKind::Server,
                    port: Some(9000),
                    enable: Some(true),
                },
                form: SetPortsForm::EnableOnly,
            },
            0,
            Tag::default(),
            &session,
        )
        .unwrap_err()
        .to_string(),
    ];
    for e in &errors {
        for s in secrets {
            assert!(!e.contains(s), "{s} leaked in {e}");
        }
    }
    // The positive control: the redaction is deliberate, the value exists.
    assert!(!user_text.is_empty() && !pass_text.is_empty());
    assert_eq!(format!("{nonce:?}"), "Nonce(<redacted>)");
}

#[test]
fn encoding_a_login_with_aes_negotiated_never_needs_the_key() {
    // Login is XOR, so a session without a key can still build it (note 5.3).
    let nonce = Nonce::new(NONCE).unwrap();
    let session = Session::new(Protection::Aes);
    let req = Request::Login {
        user: user_digest(USER, &nonce),
        password: password_digest(PASSWORD, &nonce),
    };
    let bytes = encode_request(&req, 0, Tag::default(), &session).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains(PASSWORD));
    assert!(!String::from_utf8_lossy(&bytes).contains(USER));
}
