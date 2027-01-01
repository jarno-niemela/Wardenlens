//! Tests of the password codec. A cheap "current" cost keeps them fast; the real ADR cost is
//! pinned by `the_current_cost_is_the_adr_cost` and measured by the ignored `measure_*` test.

use secrecy::SecretString;

use super::*;

const CHEAP: Cost = Cost {
    memory_kib: 64,
    iterations: 1,
    lanes: 1,
};

fn codec() -> PasswordCodec {
    PasswordCodec::with_cost(CHEAP).unwrap()
}

fn secret(s: &str) -> SecretString {
    SecretString::from(s.to_owned())
}

fn stored(c: &PasswordCodec, pw: &str) -> PasswordHash {
    c.hash(&secret(pw)).unwrap()
}

#[test]
fn the_current_cost_is_the_adr_cost() {
    assert_eq!(
        Cost::CURRENT,
        Cost {
            memory_kib: 65_536,
            iterations: 3,
            lanes: 1
        }
    );
    assert_eq!(Cost::CURRENT.units(), 1);
}

#[test]
fn a_hash_is_a_phc_string_with_the_cost_and_a_fresh_salt() {
    let c = codec();
    let a = stored(&c, "correct horse battery");
    let b = stored(&c, "correct horse battery");
    assert!(a.expose().starts_with("$argon2id$v=19$m=64,t=1,p=1$"));
    assert_ne!(a.expose(), b.expose(), "the salt is random");
    assert_eq!(stored_cost(a.expose()), Ok(CHEAP));
}

#[test]
fn the_real_cost_hash_has_the_adr_phc_prefix() {
    let c = PasswordCodec::new().unwrap();
    let h = stored(&c, "synthetic-password-1");
    assert!(
        h.expose().starts_with("$argon2id$v=19$m=65536,t=3,p=1$"),
        "{}",
        h.expose()
    );
    assert!(h.expose().len() <= 256);
}

#[test]
fn a_right_password_matches_and_a_wrong_one_does_not() {
    let c = codec();
    let h = stored(&c, "correct horse battery");
    assert!(matches!(
        c.verify(Some(&h), &secret("correct horse battery")),
        Verdict::Match { rehash: None }
    ));
    assert!(matches!(
        c.verify(Some(&h), &secret("correct horse batterz")),
        Verdict::NoMatch
    ));
}

/// Every failure case costs exactly one verification (ADR 0009 section 2.5), counted by the seam.
const SALT10: &str = "c2FsdHNhbHRzYWx0";
const HASH32: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";

type Case<'a> = (&'a str, Option<&'a PasswordHash>, String);

#[test]
fn every_failure_case_runs_exactly_one_verification() {
    let c = codec();
    let h = stored(&c, "correct horse battery");
    let huge_m = PasswordHash::new(
        "$argon2id$v=19$m=999999,t=3,p=1$c2FsdHNhbHRzYWx0$AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8",
    )
    .unwrap();
    let md5 = PasswordHash::new(
        "$argon2i$v=19$m=64,t=1,p=1$c2FsdHNhbHRzYWx0$AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8",
    )
    .unwrap();
    let garbage = PasswordHash::new("$not-a-hash$").unwrap();
    let long = "x".repeat(MAX_PASSWORD_BYTES + 1);
    let cases: [Case<'_>; 7] = [
        ("wrong password", Some(&h), "nope nope nope".to_owned()),
        ("unknown user", None, "correct horse battery".to_owned()),
        ("out-of-bounds stored", Some(&huge_m), "x".to_owned()),
        ("wrong algorithm", Some(&md5), "x".to_owned()),
        ("unparsable stored", Some(&garbage), "x".to_owned()),
        ("over-long password", Some(&h), long),
        (
            "right password",
            Some(&h),
            "correct horse battery".to_owned(),
        ),
    ];
    for (label, stored, pw) in cases {
        let before = c.verifications();
        let v = c.verify(stored, &secret(&pw));
        assert_eq!(c.verifications(), before + 1, "{label}");
        assert_eq!(
            matches!(v, Verdict::NoMatch),
            label != "right password",
            "{label}"
        );
    }
}

#[test]
fn an_over_long_password_never_matches_even_its_own_hash() {
    let c = codec();
    let pw = "y".repeat(MAX_PASSWORD_BYTES + 1);
    let h = hash_at(CHEAP, pw.as_bytes()).unwrap();
    let h = PasswordHash::new(&h).unwrap();
    assert!(matches!(c.verify(Some(&h), &secret(&pw)), Verdict::NoMatch));
}

#[test]
fn a_password_of_exactly_the_cap_is_still_verified() {
    let c = codec();
    let pw = "y".repeat(MAX_PASSWORD_BYTES);
    let h = stored(&c, &pw);
    assert!(matches!(
        c.verify(Some(&h), &secret(&pw)),
        Verdict::Match { rehash: None }
    ));
}

/// The bounds table: expected values written literally (TEST-8).
#[test]
fn stored_bounds_table() {
    let ok = |m: u32, t: u32, p: u32| {
        format!(
            "$argon2id$v=19$m={m},t={t},p={p}$c2FsdHNhbHRzYWx0$AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8"
        )
    };
    let cost = |m, t, p| {
        Ok(Cost {
            memory_kib: m,
            iterations: t,
            lanes: p,
        })
    };
    for (text, want) in [
        (ok(65_536, 3, 1), cost(65_536, 3, 1)),
        (ok(131_072, 10, 4), cost(131_072, 10, 4)),
        (ok(131_073, 3, 1), Err(PasswordError::OutOfBounds)),
        (ok(65_536, 11, 1), Err(PasswordError::OutOfBounds)),
        (ok(65_536, 3, 5), Err(PasswordError::OutOfBounds)),
        (
            "$argon2i$v=19$m=64,t=1,p=1$c2FsdHNhbHRzYWx0$AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8".to_owned(),
            Err(PasswordError::WrongAlgorithm),
        ),
        (
            "$argon2d$v=19$m=64,t=1,p=1$c2FsdHNhbHRzYWx0$AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8".to_owned(),
            Err(PasswordError::WrongAlgorithm),
        ),
        (
            "$argon2id$v=16$m=64,t=1,p=1$c2FsdHNhbHRzYWx0$AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8".to_owned(),
            Err(PasswordError::WrongVersion),
        ),
        (
            "$argon2id$v=19$m=x$a$b".to_owned(),
            Err(PasswordError::Unparsable),
        ),
        ("plain".to_owned(), Err(PasswordError::Unparsable)),
        // No salt, no hash part, a 6-byte and a 7-byte salt (refused), an 8-byte salt (the least
        // accepted), a 16-byte hash part.
        (
            "$argon2id$v=19$m=65536,t=3,p=1".to_owned(),
            Err(PasswordError::BadSalt),
        ),
        (
            format!("$argon2id$v=19$m=65536,t=3,p=1${SALT10}"),
            Err(PasswordError::BadHashLength),
        ),
        (
            format!("$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNh${HASH32}"),
            Err(PasswordError::BadSalt),
        ),
        (
            format!("$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbA${HASH32}"),
            Err(PasswordError::BadSalt),
        ),
        (
            format!("$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHQ${HASH32}"),
            cost(65_536, 3, 1),
        ),
        (
            format!("$argon2id$v=19$m=65536,t=3,p=1${SALT10}$AAECAwQFBgcICQoLDA0ODw"),
            Err(PasswordError::BadHashLength),
        ),
    ] {
        assert_eq!(stored_cost(&text), want, "{text}");
    }
}

#[test]
fn units_follow_the_stored_memory() {
    let c = codec();
    let h = |m: u32| {
        PasswordHash::new(&format!(
            "$argon2id$v=19$m={m},t=3,p=1$c2FsdHNhbHRzYWx0$AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8"
        ))
        .unwrap()
    };
    assert_eq!(c.units_for(Some(&h(65_536))), 1);
    assert_eq!(c.units_for(Some(&h(65_537))), 2);
    assert_eq!(c.units_for(Some(&h(131_072))), 2);
    // Unusable and unknown: the dummy, one unit.
    assert_eq!(c.units_for(Some(&h(999_999))), 1);
    assert_eq!(c.units_for(None), 1);
}

#[test]
fn a_hash_with_older_parameters_matches_and_comes_with_a_rehash() {
    let c = codec();
    let old = Cost {
        memory_kib: 32,
        iterations: 2,
        lanes: 1,
    };
    let h = PasswordHash::new(&hash_at(old, b"correct horse battery").unwrap()).unwrap();
    let Verdict::Match { rehash: Some(new) } = c.verify(Some(&h), &secret("correct horse battery"))
    else {
        panic!("expected a match with a rehash");
    };
    assert_eq!(stored_cost(new.expose()), Ok(CHEAP));
    // The new hash verifies the same password and carries no rehash.
    assert!(matches!(
        c.verify(Some(&new), &secret("correct horse battery")),
        Verdict::Match { rehash: None }
    ));
    // A wrong password against the older hash gets no rehash.
    assert!(matches!(
        c.verify(Some(&h), &secret("other other other")),
        Verdict::NoMatch
    ));
}

#[test]
fn neither_the_codec_nor_a_password_shows_in_debug() {
    let c = codec();
    let s = secret("synthetic-sentinel-pw");
    assert!(!format!("{s:?}").contains("sentinel"));
    assert!(!format!("{c:?}").contains(&c.dummy));
}

/// Median of 10 hashes and verifications at the ADR cost, for the PR record
/// (`cargo test -p wardenlens-api measure -- --ignored --nocapture`).
#[test]
#[ignore = "measurement, not a check"]
fn measure_argon2id_median() {
    let c = PasswordCodec::new().unwrap();
    let pw = secret("synthetic-password-1");
    let h = stored(&c, "synthetic-password-1");
    let mut times: Vec<u128> = (0..10)
        .map(|_| {
            let t = std::time::Instant::now();
            let _ = c.verify(Some(&h), &pw);
            t.elapsed().as_millis()
        })
        .collect();
    times.sort_unstable();
    // The largest stored legacy parameters the bounds allow: the L of ADR 0009 section 5.1.
    let legacy_cost = Cost {
        memory_kib: MAX_STORED_MEMORY_KIB,
        iterations: MAX_STORED_ITERATIONS,
        lanes: MAX_STORED_LANES,
    };
    let legacy =
        PasswordHash::new(&hash_at(legacy_cost, b"synthetic-password-1").unwrap()).unwrap();
    let mut legacy_times: Vec<u128> = (0..5)
        .map(|_| {
            let t = std::time::Instant::now();
            let _ = c.verify(Some(&legacy), &pw);
            t.elapsed().as_millis()
        })
        .collect();
    legacy_times.sort_unstable();
    #[expect(clippy::print_stderr, reason = "the measurement is the output")]
    {
        eprintln!("verify ms (sorted): {times:?}");
        eprintln!("legacy (m=131072,t=10,p=4) verify incl. rehash ms (sorted): {legacy_times:?}");
    }
}

/// ADR 0009 section 2.5: a stored string Argon2 refuses before any work (here a 4-byte salt
/// that `stored_cost` is not asked about) still costs one full verification: the dummy runs.
#[test]
fn an_unverifiable_string_runs_the_dummy_and_counts_exactly_one() {
    let c = codec();
    for (label, stored) in [
        (
            "short salt",
            format!("$argon2id$v=19$m=64,t=1,p=1$c2FsdA${HASH32}"),
        ),
        (
            "no hash part",
            format!("$argon2id$v=19$m=64,t=1,p=1${SALT10}"),
        ),
        ("no salt", "$argon2id$v=19$m=64,t=1,p=1".to_owned()),
        ("garbage", "not a phc string".to_owned()),
    ] {
        let before = c.verifications();
        assert_eq!(
            c.verify_bounded(&stored, b"x"),
            Check::Unverifiable,
            "{label}"
        );
        assert_eq!(c.verifications(), before + 1, "{label}: exactly the dummy");
    }
    // A plain mismatch is one verification and no dummy on top.
    let h = stored(&c, "correct horse battery");
    let before = c.verifications();
    assert_eq!(c.verify_bounded(h.expose(), b"wrong"), Check::Mismatch);
    assert_eq!(c.verifications(), before + 1);
}

/// The unusable strings of the table reach `verify` and cost one verification each, through the
/// whole path (the bounds refuse them, so the dummy runs).
#[test]
fn unverifiable_stored_hashes_cost_one_verification_through_verify() {
    let c = codec();
    for stored in [
        format!("$argon2id$v=19$m=64,t=1,p=1$c2FsdA${HASH32}"),
        format!("$argon2id$v=19$m=64,t=1,p=1${SALT10}"),
        "$argon2id$v=19$m=64,t=1,p=1".to_owned(),
    ] {
        let h = PasswordHash::new(&stored).unwrap();
        let before = c.verifications();
        assert!(matches!(c.verify(Some(&h), &secret("x")), Verdict::NoMatch));
        assert_eq!(c.verifications(), before + 1, "{stored}");
    }
}

/// #294: `user add` and `user passwd` hash with [`hash_new_password`]; a login with the production
/// codec must accept the result as current (no rehash), so a CLI-made user can log in.
#[test]
fn a_cli_hash_verifies_with_the_production_codec_as_current_cost() {
    let pw = secret("a CLI-made password");
    let hash = hash_new_password(&pw).unwrap();
    assert!(
        hash.expose().starts_with("$argon2id$v=19$m=65536,t=3,p=1$"),
        "the ADR parameters"
    );
    let codec = PasswordCodec::new().unwrap();
    match codec.verify(Some(&hash), &pw) {
        Verdict::Match { rehash: None } => {}
        other => panic!("expected a match at the current cost, got {other:?}"),
    }
    assert!(matches!(
        codec.verify(Some(&hash), &secret("another password!")),
        Verdict::NoMatch
    ));
    // A fresh salt each time.
    assert_ne!(
        hash.expose(),
        hash_new_password(&pw).unwrap().expose(),
        "salts differ"
    );
}

#[test]
fn verify_stored_is_the_production_verdict() {
    let pw = secret("a CLI-made password");
    let hash = hash_new_password(&pw).unwrap();
    assert!(verify_stored(&hash, &pw));
    assert!(!verify_stored(&hash, &secret("a CLI-made passwore")));
    assert!(!verify_stored(&hash, &secret("")));
    let junk = PasswordHash::new("$argon2id$v=19$m=65536,t=3,p=1$c2FsdA$aGFzaA").unwrap();
    assert!(!verify_stored(&junk, &pw));
}

// ---- the synthetic e2e user (ADR 0011 section 4, #470) ----

/// The two committed files of the synthetic login of the e2e harness. The password is a credential for
/// nothing; the PHC string is its hash at `Cost::CURRENT`, committed so a browser test never hashes at
/// run time (about 0.2 s per login) and so the string is reviewable.
const SYNTHETIC_PHC_FILE: &str = include_str!("../../fixtures/synthetic-user.phc");
const SYNTHETIC_PASSWORD_FILE: &str = include_str!("../../fixtures/synthetic-user.password");

/// The command that regenerates the PHC string, printed by every failure that needs it.
const REGENERATE: &str = "cargo test -p wardenlens-api --locked -- --ignored --nocapture prints_synthetic_phc \
(then put the printed line in crates/wardenlens-api/fixtures/synthetic-user.phc)";

/// Exactly one trailing line ending (`\n` or `\r\n`) is removed; nothing else is trimmed, so a password
/// with spaces keeps them (the e2e crate applies the same rule to the same files).
fn one_line_ending_removed(text: &str) -> &str {
    text.strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text)
}

#[test]
fn trimming_removes_exactly_one_trailing_line_ending_and_nothing_else() {
    for (raw, want) in [
        ("pw\n", "pw"),
        ("pw\r\n", "pw"),
        ("pw", "pw"),
        ("pw\n\n", "pw\n"),
        ("pw\r\n\r\n", "pw\r\n"),
        (" a b \n", " a b "),
        ("pw\r", "pw\r"),
        ("\npw", "\npw"),
        ("", ""),
    ] {
        assert_eq!(one_line_ending_removed(raw), want, "{raw:?}");
    }
}

#[test]
fn the_synthetic_password_has_no_whitespace_other_than_its_one_line_ending() {
    let pw = one_line_ending_removed(SYNTHETIC_PASSWORD_FILE);
    assert_ne!(pw, "");
    assert_eq!(
        pw,
        pw.trim(),
        "leading or trailing whitespace in the password file"
    );
    assert!(!pw.contains(['\n', '\r']), "more than one line");
    let phc = one_line_ending_removed(SYNTHETIC_PHC_FILE);
    assert_eq!(phc, phc.trim(), "whitespace around the PHC string");
    assert!(!phc.contains(['\n', '\r', ' ']), "more than one line");
}

/// A `Cost::CURRENT` change must regenerate the committed string: its algorithm and `m`, `t`, `p` are the
/// current ones.
#[test]
fn the_synthetic_phc_has_the_current_algorithm_and_cost() {
    let phc = one_line_ending_removed(SYNTHETIC_PHC_FILE);
    let prefix = format!(
        "$argon2id$v=19$m={},t={},p={}$",
        Cost::CURRENT.memory_kib,
        Cost::CURRENT.iterations,
        Cost::CURRENT.lanes
    );
    assert!(
        phc.starts_with(&prefix),
        "fixtures/synthetic-user.phc is {phc:?}, which does not start with {prefix:?}; regenerate it: {REGENERATE}"
    );
    assert_eq!(
        stored_cost(phc),
        Ok(Cost::CURRENT),
        "the stored cost differs from Cost::CURRENT; regenerate it: {REGENERATE}"
    );
}

/// `verify_stored` accepts the documented password against the committed string and rejects a different
/// one, so a string that matches the parameters but not the password, or a stale password file, fails the
/// gate and not a browser test.
#[test]
fn the_synthetic_password_verifies_against_the_synthetic_phc_and_another_does_not() {
    let hash = PasswordHash::new(one_line_ending_removed(SYNTHETIC_PHC_FILE)).unwrap();
    let pw = secret(one_line_ending_removed(SYNTHETIC_PASSWORD_FILE));
    assert!(
        verify_stored(&hash, &pw),
        "the committed password does not verify against the committed PHC string; regenerate it: {REGENERATE}"
    );
    for wrong in [
        "synthetic-e2e-password-2",
        "SYNTHETIC-E2E-PASSWORD-1",
        "synthetic-e2e-password-1 ",
        "synthetic-e2e-password-",
        "",
    ] {
        assert!(!verify_stored(&hash, &secret(wrong)), "{wrong:?} verified");
    }
    // The trailing newline of the file is not part of the password: with it the file does not verify.
    assert!(SYNTHETIC_PASSWORD_FILE.ends_with('\n'));
    assert!(!verify_stored(&hash, &secret(SYNTHETIC_PASSWORD_FILE)));
}

/// The generator of `fixtures/synthetic-user.phc`: hashes the committed password with the production
/// `hash_new_password` and prints the PHC string. Run by a maintainer, never by the gate:
/// `cargo test -p wardenlens-api --locked -- --ignored --nocapture prints_synthetic_phc`.
#[test]
#[ignore = "the generator of fixtures/synthetic-user.phc; run by hand"]
#[expect(
    clippy::print_stdout,
    reason = "the generator prints the string for the maintainer"
)]
fn prints_synthetic_phc() {
    let pw = secret(one_line_ending_removed(SYNTHETIC_PASSWORD_FILE));
    let hash = hash_new_password(&pw).unwrap();
    println!("{}", hash.expose());
}

// ---- generated passwords ----

fn generated(bytes: [u8; 20]) -> String {
    let made = generate_from(|out| {
        out.copy_from_slice(&bytes);
        Ok(())
    });
    made.unwrap().expose_secret().to_owned()
}

#[test]
fn a_generated_password_is_the_random_bytes_as_four_groups_of_five() {
    let count = |from: u8| std::array::from_fn(|i| from + u8::try_from(i).unwrap());
    assert_eq!(generated(count(0)), "01234-56789-abcde-fghjk");
    assert_eq!(generated(count(12)), "cdefg-hjkmn-pqrst-vwxyz");
    // Only the low five bits count, so each character has the same share of the 256 values.
    assert_eq!(generated(count(32 + 12)), generated(count(12)));
    assert_eq!(generated([255; 20]), "zzzzz-zzzzz-zzzzz-zzzzz");
}

#[test]
fn every_generated_password_is_new_and_passes_the_rules_for_one() {
    let name = wardenlens_core::user::Username::parse("alice").unwrap();
    let made: std::collections::BTreeSet<String> = (0..50)
        .map(|_| generate_password().unwrap().expose_secret().to_owned())
        .collect();
    assert_eq!(made.len(), 50);
    for password in &made {
        assert_eq!(password.len(), 23);
        assert_eq!(
            wardenlens_core::user::check_password(&name, password),
            Ok(())
        );
    }
    // Every place varies, so none is fixed or left out.
    for place in (0..23).filter(|i| i % 6 != 5) {
        let seen: std::collections::BTreeSet<u8> =
            made.iter().map(|p| p.as_bytes()[place]).collect();
        assert!(seen.len() > 8, "{place}: {seen:?}");
    }
}

#[test]
fn the_text_of_a_generated_password_fills_its_buffer() {
    let text = generated_text(&[0; 20]);
    assert_eq!((text.len(), text.capacity()), (23, 23));
}

#[test]
fn without_a_random_source_there_is_no_password() {
    let made = generate_from(|_| Err(PasswordError::Random));
    assert_eq!(made.err(), Some(PasswordError::Random));
}
