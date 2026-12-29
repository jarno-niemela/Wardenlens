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

/// The former defaults (12 h and 7 days), now an explicit configuration.
const IDLE: i64 = 43_200_000;
const ABS: i64 = 604_800_000;
const DAYS_400: i64 = 34_560_000_000;

fn old_defaults() -> SessionLimits {
    SessionLimits::new(43_200, 604_800).unwrap()
}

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
    const MAX: u64 = 34_560_000;
    assert_eq!(SessionLimits::default().idle().as_millis(), 34_560_000_000);
    assert_eq!(SessionLimits::default().absolute(), None);
    assert_eq!(SessionLimits::new(MAX, 0), Ok(SessionLimits::DEFAULT));
    assert_eq!(MAX_SESSION_LIMIT_SECS, 400 * 86_400);
    // Boundary per field (P5): the smallest and largest accepted, one outside each.
    for (idle, absolute, want) in [
        (600, 3600, None),
        (599, 3600, Some(E::IdleOutOfRange)),
        (599, 0, Some(E::IdleOutOfRange)),
        (600, 0, None),
        (MAX, MAX, None),
        (MAX + 1, 0, Some(E::IdleOutOfRange)),
        (MAX + 1, MAX, Some(E::IdleOutOfRange)),
        (u64::MAX, 0, Some(E::IdleOutOfRange)),
        (600, 1, Some(E::AbsoluteOutOfRange)),
        (600, 3599, Some(E::AbsoluteOutOfRange)),
        (600, MAX, None),
        (600, MAX + 1, Some(E::AbsoluteOutOfRange)),
        (600, u64::MAX, Some(E::AbsoluteOutOfRange)),
        // The largest values of the versions before #877.
        (604_800, 2_592_000, None),
        // Idle may equal absolute, not exceed it; without an absolute limit nothing is exceeded.
        (3600, 3600, None),
        (3601, 3600, Some(E::IdleExceedsAbsolute)),
        (3601, 0, None),
    ] {
        assert_eq!(
            SessionLimits::new(idle, absolute).err(),
            want,
            "{idle} {absolute}"
        );
    }
    assert_eq!(
        old_defaults().absolute().map(DurationMs::as_millis),
        Some(604_800_000)
    );
    for (e, needle) in [
        (E::IdleOutOfRange, "600 to 34560000"),
        (E::AbsoluteOutOfRange, "0 or 3600 to 34560000"),
        (E::IdleExceedsAbsolute, "must not exceed"),
    ] {
        assert!(e.to_string().contains(needle), "{e}");
    }
}

/// `expires_at = min(last_seen + idle, created_at + absolute)`, at the login.
#[test]
fn start_ends_at_whichever_limit_comes_first() {
    let start = |now: i64, limits: &SessionLimits| {
        SessionRecord::start(
            SessionDigest::from_bytes([1; 32]),
            UserId::new(2).unwrap(),
            ms(now),
            limits,
        )
    };
    let r = start(T0, &SessionLimits::DEFAULT).unwrap();
    assert_eq!((r.created_at, r.last_seen), (ms(T0), ms(T0)));
    assert_eq!(r.expires_at, ms(T0 + DAYS_400));
    assert_eq!(
        start(T0, &old_defaults()).unwrap().expires_at,
        ms(T0 + IDLE)
    );
    let equal = SessionLimits::new(3600, 3600).unwrap();
    assert_eq!(start(T0, &equal).unwrap().expires_at, ms(T0 + 3_600_000));
    // Past the supported range is an error, not a wrap: the last instant that still fits, and
    // one millisecond more.
    let last = UnixMs::MAX.as_i64() - DAYS_400;
    assert_eq!(
        start(last, &SessionLimits::DEFAULT).unwrap().expires_at,
        UnixMs::MAX
    );
    assert!(start(last + 1, &SessionLimits::DEFAULT).is_err());
}

/// ACCEPTANCE: the stored end alone decides, at the exact millisecond.
#[test]
fn a_session_ends_at_the_exact_millisecond_of_its_end() {
    // `last_seen` far in the past or in the future does not matter.
    for last_seen in [T0, T0 + ABS - 1, T0 + 2 * ABS] {
        let r = rec(T0, last_seen, T0 + ABS);
        for (now, ended) in [(-1, false), (0, true), (1, true)] {
            assert_eq!(r.has_ended(ms(T0 + ABS + now)), ended, "{last_seen} {now}");
        }
    }
}

/// ACCEPTANCE: used once every 400 days (less a millisecond), a session with the default limits
/// never ends; unused for 400 days it does.
#[test]
fn a_session_used_within_every_400_days_never_ends() {
    let l = SessionLimits::DEFAULT;
    let mut r = rec(T0, T0, T0 + DAYS_400);
    let mut now = T0;
    for _ in 0..20 {
        now += DAYS_400 - 1;
        assert!(!r.has_ended(ms(now)));
        r.touch(&r.used_at(ms(now), &l).unwrap());
        assert_eq!((r.last_seen, r.expires_at), (ms(now), ms(now + DAYS_400)));
    }
    assert!(r.has_ended(ms(now + DAYS_400)));
}

/// With an absolute limit, use moves the end only up to `created_at + absolute`.
#[test]
fn use_never_moves_the_end_past_the_absolute_limit() {
    let l = old_defaults();
    let mut r = rec(T0, T0, T0 + IDLE);
    let step = IDLE - 1;
    let mut now = T0;
    while now + step < T0 + ABS {
        now += step;
        r.touch(&r.used_at(ms(now), &l).unwrap());
        assert_eq!(r.expires_at, ms((now + IDLE).min(T0 + ABS)));
    }
    assert_eq!(r.expires_at, ms(T0 + ABS));
    assert!(!r.has_ended(ms(T0 + ABS - 1)));
    assert!(r.has_ended(ms(T0 + ABS)));
}

#[test]
fn a_use_carries_the_digest_and_an_end_past_2099_is_an_error() {
    let l = SessionLimits::DEFAULT;
    let r = rec(T0, T0, T0 + ABS);
    let usage = r.used_at(ms(T0 + 5), &l).unwrap();
    assert!(usage.digest.ct_eq(&r.digest));
    assert_eq!(
        (usage.at, usage.ends_at),
        (ms(T0 + 5), ms(T0 + 5 + DAYS_400))
    );
    assert!(!format!("{usage:?}").contains("[7"));
    assert!(r.used_at(UnixMs::MAX, &l).is_err());
}

/// Both columns move together and only forward, and an ended session stays ended: the clock that
/// jumps back changes nothing, the one that jumps past the end does not bring the session back.
#[test]
fn touch_moves_both_times_forward_and_never_revives() {
    let l = SessionLimits::DEFAULT;
    let mut r = rec(T0, T0 + 1000, T0 + ABS);
    let times = |r: &SessionRecord| (r.last_seen.as_i64() - T0, r.expires_at.as_i64() - T0);
    for back in [500, 1000] {
        r.touch(&r.used_at(ms(T0 + back), &l).unwrap());
        assert_eq!(times(&r), (1000, ABS), "{back}");
    }
    for ended in [ABS, ABS + 1] {
        r.touch(&r.used_at(ms(T0 + ended), &l).unwrap());
        assert_eq!(times(&r), (1000, ABS), "{ended}");
    }
    r.touch(&r.used_at(ms(T0 + 1001), &l).unwrap());
    assert_eq!(times(&r), (1001, 1001 + DAYS_400));
}

/// 512 is every user times every session of a user, so the total never ends somebody else's.
#[test]
fn the_total_cap_is_the_user_cap_times_the_sessions_of_a_user() {
    assert_eq!(MAX_SESSIONS, crate::user::MAX_USERS * MAX_SESSIONS_PER_USER);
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
