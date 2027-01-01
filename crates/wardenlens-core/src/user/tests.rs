use super::*;
use crate::session::SessionDigest;

fn ms(n: i64) -> UnixMs {
    UnixMs::new(n).unwrap()
}

#[test]
fn username_table() {
    use InvalidUsername as E;
    let max = "a".repeat(MAX_USERNAME_LEN);
    let over = "a".repeat(MAX_USERNAME_LEN + 1);
    let wide = "\u{e9}".repeat(17); // 34 bytes, 17 characters: the bound is bytes
    let ok: &[&str] = &[
        "a", "0", "alice", "a.b_c-d", "9lives", "a-", "a_", "a.", &max, "z9",
    ];
    for s in ok {
        assert_eq!(
            Username::parse(s).map(|u| u.as_str().to_owned()),
            Ok((*s).to_owned()),
            "{s:?}"
        );
    }
    let bad: &[(&str, E)] = &[
        ("", E::Empty),
        (&over, E::TooLong),
        (&wide, E::TooLong),
        ("Alice", E::Uppercase),
        ("aliCe", E::Uppercase),
        ("A", E::Uppercase),
        ("-a", E::InvalidFirstCharacter),
        (".a", E::InvalidFirstCharacter),
        ("_a", E::InvalidFirstCharacter),
        ("a b", E::InvalidCharacter),
        ("a@b", E::InvalidCharacter),
        ("a/b", E::InvalidCharacter),
        ("\u{e9}a", E::InvalidCharacter),
        ("al\u{e9}", E::InvalidCharacter),
        ("a\u{0}b", E::ForbiddenCharacter),
        ("a\nb", E::ForbiddenCharacter),
        ("a\tb", E::ForbiddenCharacter),
        ("a\u{7f}", E::ForbiddenCharacter),
        ("a\u{85}", E::ForbiddenCharacter),
        ("a\u{200b}", E::ForbiddenCharacter),
        ("a\u{202e}b", E::ForbiddenCharacter),
        ("\u{feff}a", E::ForbiddenCharacter),
        ("a\u{ad}", E::ForbiddenCharacter),
        ("a\u{fe0f}", E::ForbiddenCharacter),
        ("a\u{2028}", E::ForbiddenCharacter),
        ("a\u{e0020}", E::ForbiddenCharacter),
    ];
    for (s, want) in bad {
        assert_eq!(Username::parse(s), Err(*want), "{s:?}");
    }
}

/// SEC-10: every character `text::is_invisible` names is refused, none slips through.
#[test]
fn every_invisible_character_is_refused_in_a_username() {
    for n in 0..=0x0010_FFFF_u32 {
        let Some(c) = char::from_u32(n) else { continue };
        if !crate::text::is_invisible(c) {
            continue;
        }
        let s = format!("a{c}b");
        assert_eq!(
            Username::parse(&s),
            Err(InvalidUsername::ForbiddenCharacter),
            "U+{n:04X}"
        );
    }
}

#[test]
fn username_length_boundary_is_32_bytes() {
    assert!(Username::parse(&"a".repeat(32)).is_ok());
    assert_eq!(
        Username::parse(&"a".repeat(33)),
        Err(InvalidUsername::TooLong)
    );
}

#[test]
fn username_error_display_names_each_rule() {
    use InvalidUsername as E;
    let all = [
        (E::Empty, "empty"),
        (E::TooLong, "32 bytes"),
        (E::ForbiddenCharacter, "control or invisible"),
        (E::Uppercase, "uppercase"),
        (E::InvalidCharacter, "may only contain"),
        (E::InvalidFirstCharacter, "must start with"),
    ];
    for (e, needle) in all {
        assert!(e.to_string().contains(needle), "{e:?}: {e}");
    }
}

#[test]
fn username_display_is_the_name() {
    assert_eq!(Username::parse("bob").unwrap().to_string(), "bob");
}

#[test]
fn role_codes_round_trip_and_unknown_is_an_error() {
    assert_eq!(Role::Viewer.code(), 1);
    assert_eq!(Role::Admin.code(), 2);
    assert_eq!(Role::from_code(1), Ok(Role::Viewer));
    assert_eq!(Role::from_code(2), Ok(Role::Admin));
    for bad in [0, 3, -1, i64::MAX, i64::MIN] {
        assert_eq!(Role::from_code(bad), Err(UnknownRole(bad)));
    }
    assert!(UnknownRole(7).to_string().contains('7'));
}

#[test]
fn a_role_is_parsed_from_its_exact_name_only() {
    assert_eq!(Role::parse("viewer"), Ok(Role::Viewer));
    assert_eq!(Role::parse("admin"), Ok(Role::Admin));
    for bad in ["", "Admin", "admin ", " viewer", "root", "2", "admin\0"] {
        assert_eq!(Role::parse(bad), Err(InvalidRole), "{bad:?}");
    }
    assert!(InvalidRole.to_string().contains("viewer or admin"));
}

#[test]
fn admin_allows_everything_viewer_allows_and_not_the_reverse() {
    assert!(Role::Admin.allows(Role::Viewer));
    assert!(Role::Admin.allows(Role::Admin));
    assert!(Role::Viewer.allows(Role::Viewer));
    assert!(!Role::Viewer.allows(Role::Admin));
    assert_eq!(Role::Admin.to_string(), "admin");
    assert_eq!(Role::Viewer.as_str(), "viewer");
}

#[test]
fn user_id_is_positive() {
    assert_eq!(UserId::new(0), None);
    assert_eq!(UserId::new(-5), None);
    assert_eq!(UserId::new(1).map(UserId::get), Some(1));
    assert_eq!(UserId::new(42).unwrap().to_string(), "42");
}

#[test]
fn password_hash_shape_table() {
    use InvalidPasswordHash as E;
    let phc = "$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHQ$aGFzaA";
    assert_eq!(PasswordHash::new(phc).unwrap().expose(), phc);
    let max = format!("${}", "a".repeat(MAX_PASSWORD_HASH_LEN - 1));
    assert!(PasswordHash::new(&max).is_ok());
    let over = format!("${}", "a".repeat(MAX_PASSWORD_HASH_LEN));
    for (s, want) in [
        ("", E::Empty),
        (over.as_str(), E::TooLong),
        ("argon2id", E::NotPhc),
        ("$a b", E::NotPhc),
        ("$a\nb", E::NotPhc),
        ("$a\u{e9}", E::NotPhc),
        ("$a\u{0}", E::NotPhc),
    ] {
        assert_eq!(PasswordHash::new(s).err(), Some(want), "{s:?}");
    }
    for e in [E::Empty, E::TooLong, E::NotPhc] {
        assert_ne!(e.to_string(), "");
    }
}

/// SEC-6: neither Debug nor Display shows the content, and an error never carries it.
#[test]
fn password_hash_never_shows_its_content() {
    let secret = "$argon2id$v=19$m=65536,t=3,p=1$TOPSECRETSALT$TOPSECRETHASH";
    let h = PasswordHash::new(secret).unwrap();
    for shown in [format!("{h:?}"), format!("{h}"), format!("{h:#?}")] {
        assert!(!shown.contains("TOPSECRET"), "{shown}");
        assert!(!shown.contains("argon2"), "{shown}");
        assert!(shown.contains("redacted"), "{shown}");
    }
    let rec = UserRecord {
        id: UserId::new(1).unwrap(),
        name: Username::parse("alice").unwrap(),
        role: Role::Admin,
        password_hash: h,
        disabled: false,
        created_at: ms(1_700_000_000_000),
        password_changed_at: ms(1_700_000_000_000),
        must_change_password: false,
        preferences: UiPreferences::default(),
    };
    for shown in [format!("{rec:?}"), format!("{rec:#?}")] {
        assert!(!shown.contains("TOPSECRET"), "{shown}");
        assert!(!shown.contains("argon2"), "{shown}");
        assert!(shown.contains("alice"), "{shown}");
    }
}

#[test]
fn principal_key_is_the_token_id_or_the_user_id() {
    let uid = UserId::new(3).unwrap();
    let tid = TokenId::parse("abcdefgh").unwrap();
    let s = Principal::Session {
        user_id: uid,
        role: Role::Viewer,
        session: SessionDigest::from_bytes([1; 32]),
    };
    let t = Principal::Token {
        token_id: tid,
        role: Role::Admin,
    };
    assert_eq!(s.key(), PrincipalKey::User(uid));
    assert_eq!(t.key(), PrincipalKey::Token(tid));
    assert_ne!(s.key(), t.key());
    assert_eq!(s.role(), Role::Viewer);
    assert_eq!(t.role(), Role::Admin);
    assert!(!format!("{s:?}").contains("1, 1, 1"));
}

#[test]
fn password_rules_table() {
    use InvalidPassword as E;
    let name = Username::parse("alice").unwrap();
    let min = "p".repeat(MIN_PASSWORD_LEN);
    let max = "p".repeat(MAX_PASSWORD_LEN);
    let short = "p".repeat(MIN_PASSWORD_LEN - 1);
    let over = "p".repeat(MAX_PASSWORD_LEN + 1);
    // 6 two-byte characters are 12 bytes (accepted); 5 are 10 bytes (refused): the bound is bytes.
    let wide_ok = "\u{e9}".repeat(6);
    let wide_short = "\u{e9}".repeat(5);
    let wide_over = "\u{e9}".repeat(129); // 258 bytes, 129 characters
    let ok: &[&str] = &[
        &min,
        &max,
        &wide_ok,
        "with spaces inside it",
        "  padded pw  ",
    ];
    for p in ok {
        assert_eq!(check_password(&name, p), Ok(()), "{p:?}");
    }
    let bad: &[(&str, E)] = &[
        ("", E::TooShort),
        (&short, E::TooShort),
        (&wide_short, E::TooShort),
        (&over, E::TooLong),
        (&wide_over, E::TooLong),
        ("twelve chars\0", E::ContainsNul),
        ("\0\0\0\0\0\0\0\0\0\0\0\0", E::ContainsNul),
    ];
    for (p, e) in bad {
        assert_eq!(check_password(&name, p), Err(*e), "{p:?}");
    }
}

#[test]
fn a_password_equal_to_the_username_is_refused() {
    let long = "a".repeat(MAX_USERNAME_LEN);
    let name = Username::parse(&long).unwrap();
    assert_eq!(
        check_password(&name, &long),
        Err(InvalidPassword::EqualsUsername)
    );
    // One byte different is not equal.
    let other = format!("{long}x");
    assert_eq!(check_password(&name, &other), Ok(()));
}
