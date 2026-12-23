use proptest::prelude::*;

use super::*;

/// What [`select`] chose, in a form that can be compared.
#[derive(Debug, PartialEq, Eq)]
enum Chosen {
    Digest(Option<Algorithm>, String, String, bool),
    Basic,
}

fn choose(fields: &[&str], allow_basic: bool) -> Result<Chosen, ChallengeError> {
    let text = |v: &[u8]| String::from_utf8(v.to_vec()).unwrap();
    select(fields.iter().map(|f| f.as_bytes()), allow_basic).map(|offer| match offer {
        Offer::Digest(d) => Chosen::Digest(d.algorithm, text(&d.realm), text(&d.nonce), d.stale),
        Offer::Basic => Chosen::Basic,
    })
}

fn digest(algorithm: Option<Algorithm>, realm: &str, stale: bool) -> Chosen {
    Chosen::Digest(algorithm, realm.to_owned(), "n1".to_owned(), stale)
}

/// The forms of note 10.1, synthetic.
#[test]
fn reads_every_challenge_form_of_the_note() {
    let table = [
        (
            r#"Digest realm="DH_02AA", qop="auth", nonce="n1", stale=FALSE"#,
            "DH_02AA",
            false,
        ),
        (
            r#"Digest realm="Device_02AA", qop="auth", nonce="n1", opaque="o""#,
            "Device_02AA",
            false,
        ),
        (
            r#"Digest realm="Login to device, channel 1",qop="auth",nonce="n1""#,
            "Login to device, channel 1",
            false,
        ),
        (
            r#"Digest realm="r", qop="auth,auth-int", nonce="n1", stale=true"#,
            "r",
            true,
        ),
        (
            r#"digest QOP="auth-int , AUTH" , Realm = "r" , nonce=n1 , stale="TRUE""#,
            "r",
            true,
        ),
        (
            r#"Digest realm="", qop=auth, nonce="n1", userhash=false, domain="/", x="y""#,
            "",
            false,
        ),
    ];
    for (field, realm, stale) in table {
        assert_eq!(
            choose(&[field], false),
            Ok(digest(None, realm, stale)),
            "{field}"
        );
    }
}

/// ADR 0012 5.2: these are refused, never answered in a weaker way.
#[test]
fn a_digest_outside_the_supported_set_is_unsupported() {
    for bad in [
        r#"Digest realm="r", nonce="n1", qop="auth-int""#,
        r#"Digest realm="r", nonce="n1""#,
        r#"Digest realm="r", nonce="n1", qop="auth", algorithm=MD5-sess"#,
        r#"Digest realm="r", nonce="n1", qop="auth", algorithm=SHA-256-sess"#,
        r#"Digest realm="r", nonce="n1", qop="auth", algorithm=SHA-512-256"#,
        r#"Digest realm="r", nonce="n1", qop="auth", userhash=true"#,
        r#"Digest nonce="n1", qop="auth""#,
        r#"Digest realm="r", qop="auth""#,
        r#"Digest realm="r", nonce="", qop="auth""#,
        r#"Digest realm="r", nonce="n1", nonce="n2", qop="auth""#,
        r#"Digest realm="r", nonce="n1", qop="auth", opaque="open"#,
        r#"Digest realm="r", nonce="n1", qop="auth", opaque="open\"#,
        r#"Digest realm="r", nonce="n1", qop="auth", opaque="#,
        r#"Digest realm="r", nonce="n1", qop="auth", ="x""#,
        "Bearer",
        "NTLM TlRMTVNTUAAB==",
    ] {
        for allow_basic in [false, true] {
            assert_eq!(
                choose(&[bad], allow_basic),
                Err(ChallengeError::Unsupported),
                "{bad}"
            );
        }
        if bad.starts_with("Digest") {
            // A Digest on offer never opens the way to Basic, even one that cannot be answered.
            let both = choose(&[bad, r#"Basic realm="r""#], true);
            assert_eq!(both, Err(ChallengeError::Unsupported), "{bad}");
        }
    }
}

#[test]
fn basic_is_taken_only_alone_and_with_the_opt_in() {
    let basic = r#"Basic realm="Device_CGI""#;
    let md5 = r#"Digest realm="r", nonce="n1", qop="auth""#;
    assert_eq!(
        choose(&[basic], false),
        Err(ChallengeError::BasicNotAllowed)
    );
    assert_eq!(choose(&[basic], true), Ok(Chosen::Basic));
    let one_field = format!("{basic}, {md5}");
    for fields in [&[basic, md5][..], &[md5, basic], &[one_field.as_str()]] {
        for allow_basic in [false, true] {
            assert_eq!(choose(fields, allow_basic), Ok(digest(None, "r", false)));
        }
    }
}

/// A field that cannot be read to its end may hide a Digest, so it never leads to Basic
/// (ADR 0012 5.2), and neither does a Basic that is malformed itself.
#[test]
fn an_unreadable_field_never_leads_to_basic() {
    let digest = r#"Digest realm="r", nonce="n1", qop="auth""#;
    let basic = r#"Basic realm="x""#;
    let table = [
        vec![format!("Basic realm=, {digest}")],
        vec![format!(r#"Basic realm="x" =, {digest}"#)],
        vec![format!(r#"Basic realm="x, {digest}"#)],
        // The quotes pair up again, so that no value is left open.
        vec![r#"Basic realm="x, Digest realm="r, nonce="n1""#.to_owned()],
        vec![r#"Basic realm="x"#.to_owned()],
        vec![r#"Basic realm="x", realm="y""#.to_owned()],
        vec![basic.to_owned(), r#"Bearer realm="open"#.to_owned()],
        vec![r#"Bearer realm="open"#.to_owned(), basic.to_owned()],
        // Nothing before the unreadable text that could be called malformed.
        vec![format!("=, {digest}"), basic.to_owned()],
        vec![basic.to_owned(), format!(r#""x", {digest}"#)],
        // A parameter does not belong to the challenge of the field before.
        vec![basic.to_owned(), "x=y".to_owned()],
        vec!["=".to_owned()],
    ];
    for fields in table {
        let fields: Vec<&str> = fields.iter().map(String::as_str).collect();
        for allow_basic in [false, true] {
            let got = choose(&fields, allow_basic);
            assert_eq!(got, Err(ChallengeError::Unsupported), "{fields:?}");
        }
    }
    // A Digest that can be read is still answered beside such a field.
    let got = choose(&[r#"Basic realm="x"#, digest], true);
    assert_eq!(got, Ok(self::digest(None, "r", false)));
    // What is well-formed stays Basic: other parameters, blanks, an empty list element.
    for good in [
        "Basic",
        "Basic realm=x",
        r#"Basic realm="x" , charset="UTF-8" ,"#,
        r#"Basic realm="x",Bearer"#,
    ] {
        assert_eq!(choose(&[good], true), Ok(Chosen::Basic), "{good}");
    }
}

#[test]
fn sha_256_wins_and_the_first_of_equals_is_kept() {
    let with = |a: &str, realm: &str| {
        format!(r#"Digest realm="{realm}", nonce="n1", qop="auth", algorithm={a}"#)
    };
    let (md5, sha, other) = (
        with("MD5", "a"),
        with("\"sha-256\"", "b"),
        with("SHA-256", "c"),
    );
    let want = Ok(digest(Some(Algorithm::Sha256), "b", false));
    assert_eq!(choose(&[&md5, &sha, &other], false), want);
    assert_eq!(choose(&[&format!("{md5}, {sha}")], false), want);
    assert_eq!(
        choose(&[&md5], false),
        Ok(digest(Some(Algorithm::Md5), "a", false))
    );
}

#[test]
fn no_header_and_no_challenge_are_missing() {
    for fields in [&[][..], &[""], &[" , ,"]] {
        assert_eq!(choose(fields, true), Err(ChallengeError::Missing));
    }
}

#[test]
fn the_field_length_is_checked_at_minus_one_exact_and_plus_one() {
    for (len, ok) in [(1023, true), (1024, true), (1025, false)] {
        let head = r#"Digest realm="r", nonce="n1", qop="auth", x=""#;
        let field = format!("{head}{}\"", "y".repeat(len - head.len() - 1));
        assert_eq!(field.len(), len);
        let want = if ok {
            Ok(digest(None, "r", false))
        } else {
            Err(ChallengeError::TooLong)
        };
        assert_eq!(choose(&[&field], false), want, "{len}");
    }
}

proptest! {
    #[test]
    fn arbitrary_fields_never_panic(field in proptest::collection::vec(any::<u8>(), 0..200)) {
        let _ = select([&field[..]].into_iter(), true);
    }

    /// Well-formed parameters with hostile text around the ones that count.
    #[test]
    fn hostile_text_in_other_parameters_changes_nothing(
        noise in proptest::collection::vec(any::<u8>(), 0..100)
    ) {
        let mut field = b"Digest x=\"".to_vec();
        for b in noise {
            field.extend([b'\\', b]);
        }
        field.extend(b"\", realm=\"r\", nonce=\"n1\", qop=\"auth\"");
        let Ok(Offer::Digest(d)) = select([&field[..]].into_iter(), true) else {
            panic!("no digest")
        };
        prop_assert_eq!((&d.realm[..], &d.nonce[..]), (&b"r"[..], &b"n1"[..]));
    }
}
