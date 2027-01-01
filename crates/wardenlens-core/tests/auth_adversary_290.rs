//! Adversarial tests for #290 (ADR 0009 sections 2, 3 and 5 as amended by #404): the throttle's
//! limits and windows at the exact millisecond, the peer keys, the admission peek against
//! `try_reserve`, eviction under a flood, session expiry and ids, usernames, preferences and the
//! SEC-6 redaction. Expected values are written from the ADR text, not from the code.
#![expect(
    clippy::expect_used,
    clippy::cast_possible_wrap,
    clippy::format_push_string,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "adversarial tests: panics are the failure signal"
)]

use std::net::IpAddr;

use proptest::prelude::*;
use wardenlens_core::preferences::UiPreferences;
use wardenlens_core::session::{
    InvalidSessionId, SessionDigest, SessionId, SessionLimits, SessionRecord,
};
use wardenlens_core::throttle::{
    Commit, NameKey, PAIR_LIMIT, PEER_LIMIT, Peer, PeerKey, RESERVATION_TTL_MS, Scope, Throttle,
    USERNAME_CEILING, WINDOW_MS,
};
use wardenlens_core::time::{Timestamp, UnixMs};
use wardenlens_core::user::{
    InvalidUsername, PasswordHash, Principal, Role, UserId, UserRecord, Username,
};

const T0: i64 = 1_700_000_000_000;

fn ts(ms: i64) -> Timestamp {
    Timestamp::from_unix_millis(ms)
}

fn nk(s: &str) -> NameKey {
    NameKey::from_submitted(s)
}

fn peer(s: &str) -> Peer {
    Peer::new(s.parse::<IpAddr>().expect("test address"))
}

fn v4(i: u32) -> Peer {
    Peer::new(IpAddr::V4((0x0a00_0000 + i).into()))
}

/// One verified wrong password for (name, peer) at `now`.
fn fail(t: &mut Throttle, now: i64, n: &str, p: &Peer) {
    let r = t
        .try_reserve(ts(now), &nk(n), p)
        .expect("admitted for the setup");
    assert_eq!(t.commit_failure(r, ts(now)), Commit::InTime);
}

// ---------------------------------------------------------------- admission peek vs try_reserve

/// ADR 0009 5.2: a reservation "neither committed nor released is released by a 30 s expiry".
/// At exactly 30 s the reservation is gone for `try_reserve`; the admission peek (5.1) must not
/// still count it, or the peek answers `429` for a key that `try_reserve` admits at the same ms.
#[test]
fn peek_peer_does_not_count_a_reservation_past_its_expiry() {
    let mut t = Throttle::new();
    let p = peer("192.0.2.7");
    for _ in 0..PEER_LIMIT - 1 {
        t.record_peer_failure(ts(T0), p.key());
    }
    // The 20th unit is a reservation that leaks (never resolved).
    let _leak = t.try_reserve(ts(T0), &nk("alice"), &p).expect("19 < 20");
    assert!(t.peek_peer(ts(T0), p.key()).is_err(), "20 counted at T0");
    let at = T0 + RESERVATION_TTL_MS;
    // The peek at the expiry ms: the pending attempt has expired, 19 failures remain.
    let peek = t.peek_peer(ts(at), p.key());
    assert_eq!(
        peek,
        Ok(()),
        "the peek still counts a reservation that expired at {at}"
    );
}

/// The same disagreement, observed as the two calls of one request at one instant: the peek
/// refuses while `try_reserve` would admit (it sweeps the expired reservation first).
#[test]
fn peek_refusal_implies_try_reserve_refusal_at_the_same_instant() {
    let mut t = Throttle::new();
    let p = peer("2001:db8:5:6::9");
    for _ in 0..PEER_LIMIT - 1 {
        t.record_peer_failure(ts(T0), p.key());
    }
    let _leak = t.try_reserve(ts(T0), &nk("bob"), &p).expect("19 < 20");
    let at = T0 + RESERVATION_TTL_MS + 5_000;
    let peek = t.peek_peer(ts(at), p.key());
    let reserve = t.try_reserve(ts(at), &nk("carol"), &p);
    assert!(
        !(peek.is_err() && reserve.is_ok()),
        "peek {peek:?} refuses but try_reserve admits at the same ms"
    );
}

// ---------------------------------------------------------------- limits and windows at +-1 ms

#[test]
fn pair_admits_the_fifth_refuses_the_sixth_and_reopens_at_exactly_the_window() {
    let mut t = Throttle::new();
    let p = peer("198.51.100.4");
    for i in 0..PAIR_LIMIT {
        fail(&mut t, T0 + i as i64, "dave", &p);
    }
    let e = t.try_reserve(ts(T0 + 10), &nk("dave"), &p).unwrap_err();
    assert_eq!(e.scope, Scope::Pair);
    // The oldest failure (T0) leaves at T0 + 900 000 exactly.
    assert!(
        t.try_reserve(ts(T0 + WINDOW_MS - 1), &nk("dave"), &p)
            .is_err()
    );
    let r = t.try_reserve(ts(T0 + WINDOW_MS), &nk("dave"), &p);
    assert!(r.is_ok(), "the oldest failure has aged out at the exact ms");
    // And with it pending, the pair is again at 5.
    assert!(t.try_reserve(ts(T0 + WINDOW_MS), &nk("dave"), &p).is_err());
}

#[test]
fn pair_retry_after_rounds_up_to_whole_seconds_at_the_ms() {
    let mut t = Throttle::new();
    let p = peer("198.51.100.5");
    for _ in 0..PAIR_LIMIT {
        fail(&mut t, T0, "erin", &p);
    }
    for (now, want) in [
        (T0 + WINDOW_MS - 1, 1),
        (T0 + WINDOW_MS - 1_000, 1),
        (T0 + WINDOW_MS - 1_001, 2),
        (T0 + 1, 900),
        (T0, 900),
    ] {
        let e = t.try_reserve(ts(now), &nk("erin"), &p).unwrap_err();
        assert_eq!(
            (e.scope, e.retry_after_secs),
            (Scope::Pair, want),
            "at {now}"
        );
    }
}

#[test]
fn ceiling_admits_the_hundredth_and_refuses_the_hundred_and_first_from_a_fresh_peer() {
    let mut t = Throttle::new();
    // 100 failures from 100 distinct IPv4 peers (each pair and peer far below its limit).
    for i in 0..USERNAME_CEILING as u32 {
        fail(&mut t, T0, "frank", &v4(1_000 + i));
    }
    let e = t
        .try_reserve(ts(T0 + 1), &nk("frank"), &v4(50_000))
        .unwrap_err();
    assert_eq!(e.scope, Scope::UsernameCeiling);
    assert!(
        t.try_reserve(ts(T0 + WINDOW_MS - 1), &nk("FRANK"), &v4(50_001))
            .is_err()
    );
    assert!(
        t.try_reserve(ts(T0 + WINDOW_MS), &nk("frank"), &v4(50_002))
            .is_ok()
    );
}

#[test]
fn ceiling_with_99_failures_still_admits_a_fresh_pair() {
    let mut t = Throttle::new();
    for i in 0..(USERNAME_CEILING as u32 - 1) {
        fail(&mut t, T0, "gina", &v4(2_000 + i));
    }
    assert!(t.try_reserve(ts(T0), &nk("gina"), &v4(60_000)).is_ok());
    // Now 99 + 1 pending: the next is refused.
    assert_eq!(
        t.try_reserve(ts(T0), &nk("gina"), &v4(60_001))
            .unwrap_err()
            .scope,
        Scope::UsernameCeiling
    );
}

#[test]
fn peer_hard_limit_twenty_exact_and_reopens_at_window() {
    let mut t = Throttle::new();
    let p = peer("203.0.113.9");
    for i in 0..PEER_LIMIT {
        fail(&mut t, T0 + i as i64, &format!("u{i}"), &p);
    }
    let e = t.try_reserve(ts(T0 + 100), &nk("new"), &p).unwrap_err();
    assert_eq!(e.scope, Scope::Peer);
    assert_eq!(
        t.peek_peer(ts(T0 + WINDOW_MS - 1), p.key())
            .unwrap_err()
            .scope,
        Scope::Peer
    );
    assert_eq!(t.peek_peer(ts(T0 + WINDOW_MS), p.key()), Ok(()));
    assert!(t.try_reserve(ts(T0 + WINDOW_MS), &nk("new"), &p).is_ok());
}

#[test]
fn global_soft_sixty_refuses_only_a_dirty_pair() {
    let mut t = Throttle::new();
    // 60 failures over 60 distinct names and peers: no pair, username or peer near a limit.
    for i in 0..60u32 {
        fail(&mut t, T0, &format!("g{i}"), &v4(3_000 + i));
    }
    // A clean pair passes.
    let r = t
        .try_reserve(ts(T0), &nk("clean"), &v4(9_999))
        .expect("clean pair");
    t.release(r, ts(T0));
    // A dirty pair (g0 from its own peer) is refused by the global soft bucket.
    let e = t.try_reserve(ts(T0), &nk("g0"), &v4(3_000)).unwrap_err();
    assert_eq!(e.scope, Scope::Global);
}

// ---------------------------------------------------------------- keys

#[test]
fn peer_key_table() {
    let k = |s: &str| peer(s).key();
    // IPv4 full address; mapped is the same key and the same pair address.
    assert_eq!(k("10.0.0.1"), PeerKey::V4([10, 0, 0, 1]));
    assert_eq!(k("::ffff:10.0.0.1"), PeerKey::V4([10, 0, 0, 1]));
    assert_eq!(peer("::ffff:10.0.0.1").addr(), peer("10.0.0.1").addr());
    // Every loopback form is the one key.
    for l in [
        "127.0.0.1",
        "127.255.255.254",
        "::1",
        "::ffff:127.0.0.1",
        "::ffff:127.9.9.9",
    ] {
        assert_eq!(k(l), PeerKey::Loopback, "{l}");
    }
    // IPv6 /64.
    assert_eq!(k("2001:db8:1:2::1"), k("2001:db8:1:2:ffff:ffff:ffff:ffff"));
    assert_ne!(k("2001:db8:1:2::1"), k("2001:db8:1:3::1"));
    assert_eq!(k("fe80::1"), k("fe80::2"));
    // Tailnet /48: full address, both edges of the prefix; just outside it is a /64 key.
    assert_ne!(k("fd7a:115c:a1e0::1"), k("fd7a:115c:a1e0::2"));
    assert!(matches!(k("fd7a:115c:a1e0::"), PeerKey::V6Full(_)));
    assert!(matches!(
        k("fd7a:115c:a1e0:ffff:ffff:ffff:ffff:ffff"),
        PeerKey::V6Full(_)
    ));
    assert!(matches!(k("fd7a:115c:a1e1::1"), PeerKey::V6Net(_)));
    assert!(matches!(
        k("fd7a:115c:a1df:ffff:ffff:ffff:ffff:ffff"),
        PeerKey::V6Net(_)
    ));
    assert_eq!(k("fd7a:115c:a1e1::1"), k("fd7a:115c:a1e1::2"));
    // Tailnet IPv4 is already a full address.
    assert_ne!(k("100.64.0.1"), k("100.64.0.2"));
}

#[test]
fn name_key_cuts_at_64_bytes_on_a_char_boundary_and_lowercases_ascii_only() {
    assert_eq!(nk(&"A".repeat(100)).as_str(), "a".repeat(64));
    // 63 ASCII then a 2-byte char: the char would end at byte 65, so it is cut.
    let s = format!("{}é", "a".repeat(63));
    assert_eq!(nk(&s).as_str(), "a".repeat(63));
    // 62 + 2-byte = 64 exactly: kept.
    let s = format!("{}é", "a".repeat(62));
    assert_eq!(nk(&s).as_str(), s);
    assert_eq!(nk("ÉLISE").as_str(), "Élise");
    assert_eq!(nk(""), nk(""));
    assert_eq!(nk("Alice"), nk("aLICE"));
    // Debug shows no text.
    let d = format!("{:?}", nk("hunter2-secret"));
    assert!(!d.contains("hunter2"), "{d}");
}

// ---------------------------------------------------------------- eviction and memory

/// A pending peer key is never evicted by a flood of 5000 other peer keys (the eviction rule of
/// 5.3: "among keys with nothing pending"), so its failures survive the flood. The flood uses
/// the peer-only charge so the global soft bucket stays out of the way.
#[test]
fn a_flood_of_new_peer_keys_never_evicts_a_pending_peer_key() {
    let mut t = Throttle::new();
    let target = peer("192.0.2.200");
    for _ in 0..(PEER_LIMIT - 2) {
        t.record_peer_failure(ts(T0), target.key());
    }
    let held = t
        .try_reserve(ts(T0 + 10), &nk("zed"), &target)
        .expect("18 < 20");
    // 5000 distinct peer keys, later in time: the peer map overflows 4096, and the target's
    // newest failure is the oldest of all.
    for i in 0..5_000u32 {
        t.record_peer_failure(ts(T0 + 100 + i64::from(i)), v4(100_000 + i).key());
    }
    assert_eq!(t.release(held, ts(T0 + 10_000)), Commit::InTime);
    // 18 failures survived: one more charge is 19 (peek admits), the next is 20 (peek refuses).
    t.record_peer_failure(ts(T0 + 10_001), target.key());
    assert_eq!(t.peek_peer(ts(T0 + 10_001), target.key()), Ok(()));
    t.record_peer_failure(ts(T0 + 10_002), target.key());
    assert_eq!(
        t.peek_peer(ts(T0 + 10_002), target.key())
            .unwrap_err()
            .scope,
        Scope::Peer,
        "the pending peer key was evicted by the flood"
    );
}

/// A flood of 20 000 reserve calls with no resolution: never more than 1024 in flight, and every
/// further call is a capacity answer, not a panic.
#[test]
fn a_reservation_flood_is_capped() {
    let mut t = Throttle::new();
    let mut held = Vec::new();
    for i in 0..20_000u32 {
        if let Ok(r) = t.try_reserve(ts(T0), &nk(&format!("n{i}")), &v4(200_000 + i)) {
            held.push(r);
        }
        assert!(t.reservations_in_flight() <= 1024);
    }
    assert_eq!(held.len(), 1024);
    // After the TTL they are all swept by the next call.
    let r = t.try_reserve(ts(T0 + RESERVATION_TTL_MS), &nk("x"), &v4(1));
    assert!(r.is_ok());
    assert_eq!(t.reservations_in_flight(), 1);
    assert_eq!(t.expired_reservations(), 1024);
    // Late resolutions of all of them: Late, no panic.
    for h in held {
        assert_eq!(t.release(h, ts(T0 + RESERVATION_TTL_MS)), Commit::Late);
    }
}

#[test]
fn extreme_timestamps_never_panic() {
    let mut t = Throttle::new();
    let p = peer("192.0.2.1");
    for now in [i64::MIN, -1, 0, i64::MAX, i64::MIN, i64::MAX] {
        if let Ok(r) = t.try_reserve(ts(now), &nk("a"), &p) {
            t.commit_failure(r, ts(now));
        }
        t.record_peer_failure(ts(now), p.key());
        let _ = t.peek_peer(ts(now), p.key());
        t.clear_name(ts(now), &nk("a"));
    }
}

// ---------------------------------------------------------------- sessions

fn ums(n: i64) -> UnixMs {
    UnixMs::new(n).expect("in range")
}

#[test]
fn session_expiry_idle_or_absolute_at_the_exact_ms() {
    let limits = SessionLimits::new(600, 3600).expect("valid");
    let mut s = SessionRecord::start(
        SessionDigest::from_bytes([1; 32]),
        UserId::new(1).unwrap(),
        ums(T0),
        &limits,
    )
    .expect("in range");
    // ADR 0020 section 1: the stored end is the nearer of the two limits.
    assert_eq!(s.expires_at, ums(T0 + 600_000));
    assert!(!s.has_ended(ums(T0 + 599_999)));
    assert!(s.has_ended(ums(T0 + 600_000)));
    // Kept alive: idle never passes, absolute ends it at the exact ms.
    let mut now = T0;
    while now + 599_000 < T0 + 3_600_000 {
        now += 599_000;
        s.touch(&s.used_at(ums(now), &limits).expect("in range"));
    }
    assert!(!s.has_ended(ums(T0 + 3_599_999)));
    assert!(s.has_ended(ums(T0 + 3_600_000)));
    // touch never moves last_seen backwards.
    let before = s.last_seen;
    s.touch(&s.used_at(ums(T0), &limits).expect("in range"));
    assert_eq!(s.last_seen, before);
}

#[test]
fn session_limits_ranges_and_order() {
    assert!(SessionLimits::new(599, 3600).is_err());
    assert!(SessionLimits::new(600, 3599).is_err());
    // ADR 0020 section 1: both maxima are 400 days.
    assert!(SessionLimits::new(34_560_001, 34_560_000).is_err());
    assert!(SessionLimits::new(604_800, 34_560_001).is_err());
    assert!(SessionLimits::new(3601, 3600).is_err());
    assert!(SessionLimits::new(3600, 3600).is_ok());
    assert!(SessionLimits::new(604_800, 2_592_000).is_ok());
}

/// An independent decoder: unpadded base64url of 43 characters into 32 bytes, or `None` for any
/// other length, a character outside the alphabet or non-zero trailing bits.
fn oracle_decode(s: &str) -> Option<[u8; 32]> {
    let alpha = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    if s.len() != 43 {
        return None;
    }
    let mut bits = String::new();
    for c in s.chars() {
        let v = alpha.find(c)?;
        bits.push_str(&format!("{v:06b}"));
    }
    if &bits[256..] != "00" {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&bits[i * 8..i * 8 + 8], 2).ok()?;
    }
    Some(out)
}

proptest! {
    #[test]
    fn session_id_round_trips_and_parse_matches_the_oracle(bytes in any::<[u8; 32]>()) {
        let id = SessionId::from_bytes(bytes);
        let v = id.expose_cookie_value();
        prop_assert_eq!(v.len(), 43);
        prop_assert_eq!(oracle_decode(&v), Some(bytes));
        let back = SessionId::parse(&v).expect("own output parses");
        prop_assert_eq!(back.as_bytes(), &bytes);
    }

    #[test]
    fn session_id_parse_agrees_with_the_oracle_on_arbitrary_text(
        s in proptest::string::string_regex("[A-Za-z0-9_=+/é\\-]{40,45}").unwrap()
    ) {
        let got = SessionId::parse(&s).ok().map(|i| *i.as_bytes());
        prop_assert_eq!(got, oracle_decode(&s), "{}", s);
    }
}

#[test]
fn session_id_last_character_must_have_zero_trailing_bits() {
    let alpha = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    for (i, c) in alpha.chars().enumerate() {
        let s = format!("{}{c}", "A".repeat(42));
        let r = SessionId::parse(&s);
        if i % 4 == 0 {
            assert!(r.is_ok(), "{s}");
        } else {
            assert_eq!(r.err(), Some(InvalidSessionId::NonCanonical), "{s}");
        }
    }
    // 43 bytes but multibyte: refused, no panic.
    let s = format!("{}é", "A".repeat(41));
    assert_eq!(s.len(), 43);
    assert_eq!(
        SessionId::parse(&s).err(),
        Some(InvalidSessionId::NotBase64Url)
    );
    assert_eq!(
        SessionId::parse(&format!("{}=", "A".repeat(42))).err(),
        Some(InvalidSessionId::NotBase64Url)
    );
    assert_eq!(
        SessionId::parse(&"A".repeat(44)).err(),
        Some(InvalidSessionId::WrongLength)
    );
    assert_eq!(
        SessionId::parse("").err(),
        Some(InvalidSessionId::WrongLength)
    );
}

// ---------------------------------------------------------------- usernames

fn oracle_username(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 32
        && b.iter()
            .all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'))
        && matches!(b[0], b'a'..=b'z' | b'0'..=b'9')
}

proptest! {
    #[test]
    fn username_parse_matches_the_oracle(
        s in proptest::string::string_regex("[a-zA-Z0-9._\\- \u{0}\u{7f}\u{200b}\u{202e}\u{301}é\u{feff}\u{ad}]{0,40}").unwrap()
    ) {
        let got = Username::parse(&s);
        prop_assert_eq!(got.is_ok(), oracle_username(&s), "{:?} -> {:?}", s, got);
        if let Ok(u) = got {
            prop_assert_eq!(u.as_str(), s.as_str());
        }
    }
}

#[test]
fn username_table() {
    use InvalidUsername as E;
    let a32 = "a".repeat(32);
    let a33 = "a".repeat(33);
    let cases: &[(&str, Result<(), E>)] = &[
        ("", Err(E::Empty)),
        ("a", Ok(())),
        ("0", Ok(())),
        (&a32, Ok(())),
        (&a33, Err(E::TooLong)),
        ("Alice", Err(E::Uppercase)),
        ("al\nice", Err(E::ForbiddenCharacter)),
        ("al\u{0}ice", Err(E::ForbiddenCharacter)),
        ("al\u{200b}ice", Err(E::ForbiddenCharacter)),
        ("al\u{202e}ice", Err(E::ForbiddenCharacter)),
        ("al\u{ad}ice", Err(E::ForbiddenCharacter)),
        ("al\u{feff}ice", Err(E::ForbiddenCharacter)),
        ("al ice", Err(E::InvalidCharacter)),
        ("alïce", Err(E::InvalidCharacter)),
        (".alice", Err(E::InvalidFirstCharacter)),
        ("-alice", Err(E::InvalidFirstCharacter)),
        ("_alice", Err(E::InvalidFirstCharacter)),
        ("a.b_c-d", Ok(())),
    ];
    for (s, want) in cases {
        assert_eq!(Username::parse(s).map(|_| ()), *want, "{s:?}");
    }
    // 31 'a' + a 2-byte char is 33 bytes: refused on length, not accepted on chars.
    assert_eq!(
        Username::parse(&format!("{}é", "a".repeat(31))).err(),
        Some(E::TooLong)
    );
}

// ---------------------------------------------------------------- SEC-6

#[test]
fn secrets_never_appear_in_debug_or_display() {
    let phc = "$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHRzYWx0$SECRETHASHVALUEabcdef";
    let h = PasswordHash::new(phc).expect("phc shape");
    let rec = UserRecord {
        id: UserId::new(3).unwrap(),
        name: Username::parse("ann").unwrap(),
        role: Role::Admin,
        password_hash: h.clone(),
        disabled: false,
        created_at: ums(T0),
        password_changed_at: ums(T0),
        must_change_password: false,
        preferences: UiPreferences::default(),
    };
    let digest_bytes = [0xab; 32];
    let p = Principal::Session {
        user_id: UserId::new(3).unwrap(),
        role: Role::Viewer,
        session: SessionDigest::from_bytes(digest_bytes),
    };
    let id = SessionId::from_bytes([0xcd; 32]);
    let cookie = id.expose_cookie_value();
    let texts = [
        format!("{h:?}"),
        format!("{h}"),
        format!("{h:#?}"),
        format!("{rec:?}"),
        format!("{rec:#?}"),
        format!("{p:?}"),
        format!("{id:?}"),
        format!("{:?}", SessionDigest::from_bytes(digest_bytes)),
    ];
    for t in &texts {
        assert!(!t.contains("SECRETHASH"), "{t}");
        assert!(!t.contains("argon2id"), "{t}");
        assert!(!t.contains(&cookie), "{t}");
        assert!(
            !t.contains("171") && !t.contains("ab, ab") && !t.contains("0xab"),
            "{t}"
        );
        assert!(!t.contains("205") && !t.contains("cd, cd"), "{t}");
    }
    // The error for a refused hash carries nothing of the text either.
    let bad = PasswordHash::new("$argon2id SECRET with space").unwrap_err();
    assert!(!format!("{bad:?} {bad}").contains("SECRET"));
}

// ---------------------------------------------------------------- preferences

#[derive(serde::Deserialize, serde::Serialize, Debug, PartialEq)]
struct Doc {
    p: UiPreferences,
}

fn de(s: &str) -> Result<UiPreferences, String> {
    toml::from_str::<Doc>(s)
        .map(|d| d.p)
        .map_err(|e| e.to_string())
}

#[test]
fn preferences_defaults_ranges_and_round_trip() {
    let d = UiPreferences::default();
    assert_eq!(
        (
            d.grid_max(),
            d.tile_min_width(),
            d.tile_min_height(),
            d.recent_motion_minutes(),
            d.recap_speed()
        ),
        (8, 320, 180, 10, 2)
    );
    assert_eq!(de("[p]\n"), Ok(d));
    assert!(de("[p]\ngrid_max = 0\n").is_err());
    assert!(de("[p]\ngrid_max = 17\n").is_err());
    assert!(de("[p]\ngrid_max = 16\n").is_ok());
    assert!(de("[p]\ngrid_max = -1\n").is_err());
    assert!(de("[p]\ngrid_max = 8.0\n").is_err());
    assert!(de("[p]\nrecap_speed = 9\n").is_err());
    assert!(de("[p]\nbogus = 1\n").is_err());
    let doc = Doc {
        p: UiPreferences::new(16, 1280, 720, 120, 8).unwrap(),
    };
    let v = toml::Value::try_from(&doc).unwrap();
    assert_eq!(v.try_into::<Doc>().unwrap(), doc);
}

/// "A missing field is its default; an unknown field is an error": the document is a map of
/// named fields. A positional array is not a preferences document.
#[test]
fn preferences_refuse_a_positional_array() {
    assert!(
        de("p = [8, 320, 180, 10, 2]\n").is_err(),
        "a positional array was accepted as preferences"
    );
}
