use super::*;

fn ms(n: i64) -> UnixMs {
    UnixMs::new(n).unwrap()
}

const T0: i64 = 1_700_000_000_000;

fn rec(created: i64, last_seen: i64, expires: i64) -> SessionRecord {
    SessionRecord {
        digest: SessionDigest::from_bytes([7; 32]),
        user_id: UserId::new(1).unwrap(),
        created_at: ms(created),
        last_seen: ms(last_seen),
        expires_at: ms(expires),
    }
}

const IDLE: i64 = 43_200_000;
const ABS: i64 = 604_800_000;

#[test]
fn session_id_literal_vectors() {
    // 32 zero bytes: 42 'A's and the last character of zero trailing bits.
    let zero = SessionId::from_bytes([0; 32]);
    assert_eq!(zero.expose_cookie_value(), "A".repeat(43));
    let ff = SessionId::from_bytes([0xff; 32]);
    // 256 bits of ones: 42 full sextets '_' and the last two data bits then two zero bits: 0b111100 = '8'.
    assert_eq!(ff.expose_cookie_value(), format!("{}8", "_".repeat(42)));
    let mut b = [0u8; 32];
    for (i, x) in b.iter_mut().enumerate() {
        *x = u8::try_from(i).unwrap();
    }
    assert_eq!(
        SessionId::from_bytes(b).expose_cookie_value(),
        "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8"
    );
}

#[test]
fn session_id_round_trips() {
    for seed in 0..=255u8 {
        let mut b = [0u8; 32];
        for (i, x) in b.iter_mut().enumerate() {
            *x = seed
                .wrapping_mul(31)
                .wrapping_add(u8::try_from(i).unwrap().wrapping_mul(7));
        }
        let id = SessionId::from_bytes(b);
        let text = id.expose_cookie_value();
        assert_eq!(text.len(), SESSION_ID_CHARS);
        assert!(SessionId::parse(&text).unwrap().ct_eq(&id), "seed {seed}");
    }
}

#[test]
fn session_id_parse_table() {
    use InvalidSessionId as E;
    let good = "A".repeat(43);
    assert!(SessionId::parse(&good).is_ok());
    let cases: Vec<(String, E)> = vec![
        (String::new(), E::WrongLength),
        ("A".repeat(42), E::WrongLength),
        ("A".repeat(44), E::WrongLength),
        (format!("{}=", "A".repeat(42)), E::NotBase64Url),
        (format!("{}+", "A".repeat(42)), E::NotBase64Url),
        (format!("{}/", "A".repeat(42)), E::NotBase64Url),
        (format!("{}\u{e9}", "A".repeat(41)), E::NotBase64Url), // 41 + 2 bytes = 43 bytes
        (format!("{} ", "A".repeat(42)), E::NotBase64Url),
        (format!("{}\n", "A".repeat(42)), E::NotBase64Url),
        // Last character 'B' = 000001: trailing bits non-zero.
        (format!("{}B", "A".repeat(42)), E::NonCanonical),
        (format!("{}C", "A".repeat(42)), E::NonCanonical),
        (format!("{}D", "A".repeat(42)), E::NonCanonical),
    ];
    for (s, want) in cases {
        assert_eq!(SessionId::parse(&s).err(), Some(want), "{s:?}");
    }
    // The four canonical last characters (low two bits zero): A, E, I, M ... all accepted.
    for last in [
        'A', 'E', 'I', 'M', 'Q', 'U', 'Y', 'c', 'g', 'k', 'o', 's', 'w', '0', '4', '8',
    ] {
        assert!(
            SessionId::parse(&format!("{}{last}", "A".repeat(42))).is_ok(),
            "{last}"
        );
    }
    for e in [E::WrongLength, E::NotBase64Url, E::NonCanonical] {
        assert_ne!(e.to_string(), "");
    }
}

/// SEC-6: the id and its digest never show their bytes.
#[test]
fn secrets_never_show_in_debug() {
    let id = SessionId::from_bytes([0xAB; 32]);
    let d = SessionDigest::from_bytes([0xCD; 32]);
    for shown in [
        format!("{id:?}"),
        format!("{id:#?}"),
        format!("{d:?}"),
        format!("{d:#?}"),
    ] {
        assert!(shown.contains("redacted"), "{shown}");
        for needle in ["171", "205", "ab", "AB", "cd", "CD", "0xab"] {
            assert!(!shown.contains(needle), "{shown} has {needle}");
        }
    }
    let r = rec(T0, T0, T0 + ABS);
    assert!(!format!("{r:?}").contains("[7"));
    let li = LoginInsert {
        session: r,
        expected_password_changed_at: ms(T0),
        revoke: Some(d),
    };
    let shown = format!("{li:?}");
    assert!(!shown.contains("205") && !shown.contains("[7"), "{shown}");
}

#[test]
fn limits_defaults_and_ranges() {
    use InvalidSessionLimits as E;
    assert_eq!(SessionLimits::default().idle().as_millis(), 43_200_000);
    assert_eq!(SessionLimits::default().absolute().as_millis(), 604_800_000);
    assert_eq!(
        SessionLimits::new(43_200, 604_800),
        Ok(SessionLimits::DEFAULT)
    );
    // Boundary per field (P5): the smallest and largest accepted, one outside each.
    assert!(SessionLimits::new(600, 3600).is_ok());
    assert_eq!(SessionLimits::new(599, 3600), Err(E::IdleOutOfRange));
    assert!(SessionLimits::new(604_800, 2_592_000).is_ok());
    assert_eq!(
        SessionLimits::new(604_801, 2_592_000),
        Err(E::IdleOutOfRange)
    );
    assert_eq!(SessionLimits::new(600, 3599), Err(E::AbsoluteOutOfRange));
    assert_eq!(
        SessionLimits::new(600, 2_592_001),
        Err(E::AbsoluteOutOfRange)
    );
    // Idle may equal absolute, not exceed it.
    assert!(SessionLimits::new(3600, 3600).is_ok());
    assert_eq!(SessionLimits::new(3601, 3600), Err(E::IdleExceedsAbsolute));
    for e in [
        E::IdleOutOfRange,
        E::AbsoluteOutOfRange,
        E::IdleExceedsAbsolute,
    ] {
        assert_ne!(e.to_string(), "");
    }
}

#[test]
fn start_sets_the_absolute_expiry() {
    let r = SessionRecord::start(
        SessionDigest::from_bytes([1; 32]),
        UserId::new(2).unwrap(),
        ms(T0),
        &SessionLimits::DEFAULT,
    )
    .unwrap();
    assert_eq!(r.created_at, ms(T0));
    assert_eq!(r.last_seen, ms(T0));
    assert_eq!(r.expires_at, ms(T0 + ABS));
    // Past the supported range is an error, not a wrap.
    let late = ms(4_102_444_799_999);
    assert!(
        SessionRecord::start(
            SessionDigest::from_bytes([1; 32]),
            UserId::new(2).unwrap(),
            late,
            &SessionLimits::DEFAULT
        )
        .is_err()
    );
}

/// ACCEPTANCE: idle-or-absolute, whichever comes first, at the exact millisecond (P5).
#[test]
fn expiry_boundaries_at_the_exact_millisecond() {
    let l = SessionLimits::DEFAULT;
    let r = rec(T0, T0, T0 + ABS);
    // Idle: last_seen + 12 h.
    assert_eq!(r.state(ms(T0 + IDLE - 1), &l), SessionState::Active);
    assert_eq!(r.state(ms(T0 + IDLE), &l), SessionState::IdleExpired);
    assert_eq!(r.state(ms(T0 + IDLE + 1), &l), SessionState::IdleExpired);
    // Absolute: kept alive by activity, then ends at created + 7 d regardless.
    let busy = rec(T0, T0 + ABS - 1000, T0 + ABS);
    assert_eq!(busy.state(ms(T0 + ABS - 1), &l), SessionState::Active);
    assert_eq!(busy.state(ms(T0 + ABS), &l), SessionState::AbsoluteExpired);
    assert_eq!(
        busy.state(ms(T0 + ABS + 1), &l),
        SessionState::AbsoluteExpired
    );
    // Both at once: absolute wins (a stable, reported reason).
    let both = rec(T0, T0 + ABS - IDLE, T0 + ABS);
    assert_eq!(both.state(ms(T0 + ABS), &l), SessionState::AbsoluteExpired);
    // Idle first when it comes first, one ms before absolute.
    let idle_first = rec(T0, T0 + ABS - IDLE - 5, T0 + ABS);
    assert_eq!(
        idle_first.state(ms(T0 + ABS - 5), &l),
        SessionState::IdleExpired
    );
    assert_eq!(idle_first.state(ms(T0 + ABS - 6), &l), SessionState::Active);
}

#[test]
fn expiry_uses_the_configured_idle_limit() {
    let l = SessionLimits::new(600, 3600).unwrap();
    let r = rec(T0, T0, T0 + 3_600_000);
    assert_eq!(r.state(ms(T0 + 599_999), &l), SessionState::Active);
    assert_eq!(r.state(ms(T0 + 600_000), &l), SessionState::IdleExpired);
    assert_eq!(
        r.state(ms(T0 + 3_600_000), &l),
        SessionState::AbsoluteExpired
    );
}

#[test]
fn touch_only_moves_last_seen_forward() {
    let mut r = rec(T0, T0 + 1000, T0 + ABS);
    r.touch(ms(T0 + 500));
    assert_eq!(r.last_seen, ms(T0 + 1000));
    r.touch(ms(T0 + 2000));
    assert_eq!(r.last_seen, ms(T0 + 2000));
    r.touch(ms(T0 + 2000));
    assert_eq!(r.last_seen, ms(T0 + 2000));
}

#[test]
fn caps_are_the_adr_numbers() {
    assert_eq!(MAX_SESSIONS_PER_USER, 8);
    assert_eq!(MAX_SESSIONS, 512);
    assert_eq!(SESSION_ID_CHARS, 43);
}

#[test]
fn ct_eq_compares_every_byte() {
    let a = SessionDigest::from_bytes([5; 32]);
    assert!(a.ct_eq(&SessionDigest::from_bytes([5; 32])));
    for i in 0..32 {
        let mut b = [5u8; 32];
        b[i] = 6;
        assert!(!a.ct_eq(&SessionDigest::from_bytes(b)), "byte {i}");
    }
    let id = SessionId::from_bytes([9; 32]);
    assert!(id.ct_eq(&SessionId::from_bytes([9; 32])));
    assert!(!id.ct_eq(&SessionId::from_bytes([8; 32])));
}
