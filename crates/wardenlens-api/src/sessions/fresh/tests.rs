//! The tokens of the fresh checks (ADR 0020 section 5) on tokio's paused clock.

use axum::http::HeaderValue;

use super::*;

fn session(n: usize) -> SessionDigest {
    let mut bytes = [0u8; 32];
    bytes[..8].copy_from_slice(&n.to_le_bytes());
    SessionDigest::from_bytes(bytes)
}

fn with(values: &[&str]) -> HeaderMap {
    let mut h = HeaderMap::new();
    for v in values {
        h.append(FRESH_HEADER, HeaderValue::from_str(v).unwrap());
    }
    h
}

/// The user of session `n`: eight sessions each, as the store allows.
fn user(n: usize) -> UserId {
    UserId::new(i64::try_from((n / MAX_SESSIONS_PER_USER).saturating_add(1)).unwrap()).unwrap()
}

fn grant(t: &FreshTokens, n: usize) -> String {
    t.grant(&session(n), user(n)).unwrap().fresh_token
}

#[tokio::test(start_paused = true)]
async fn a_token_counts_for_600_seconds_and_not_a_millisecond_more() {
    let t = FreshTokens::default();
    let check = t.grant(&session(1), user(1)).unwrap();
    assert_eq!(check.valid_secs, 600);
    let headers = with(&[&check.fresh_token]);
    assert!(t.is_fresh(&session(1), &headers));
    tokio::time::advance(Duration::from_millis(599_999)).await;
    assert!(t.is_fresh(&session(1), &headers));
    tokio::time::advance(Duration::from_millis(1)).await;
    assert!(!t.is_fresh(&session(1), &headers));
}

#[tokio::test(start_paused = true)]
async fn only_the_token_of_the_session_in_one_header_counts() {
    let t = FreshTokens::default();
    let (one, two) = (grant(&t, 1), grant(&t, 2));
    assert_eq!(one.len(), 43);
    assert_ne!(one, two);
    let zeros = "A".repeat(43);
    let long = format!("{one}A");
    let padded = format!("{one}=");
    for (what, values) in [
        ("none", vec![]),
        ("empty", vec![""]),
        ("of another session", vec![two.as_str()]),
        ("twice", vec![one.as_str(), one.as_str()]),
        ("short", vec![&one[..42]]),
        ("long", vec![long.as_str()]),
        ("padded", vec![padded.as_str()]),
        (
            "not base64url",
            vec!["+++++++++++++++++++++++++++++++++++++++++++"],
        ),
        ("zeros", vec![zeros.as_str()]),
    ] {
        assert!(!t.is_fresh(&session(1), &with(&values)), "{what}");
    }
    assert!(t.is_fresh(&session(1), &with(&[&one])));
    assert!(!t.is_fresh(&session(3), &with(&[&one])), "no such session");
}

#[tokio::test(start_paused = true)]
async fn a_newer_check_replaces_the_older_and_a_logout_ends_it() {
    let t = FreshTokens::default();
    let old = grant(&t, 1);
    let new = grant(&t, 1);
    assert!(!t.is_fresh(&session(1), &with(&[&old])));
    assert!(t.is_fresh(&session(1), &with(&[&new])));
    t.forget(&session(1));
    assert!(!t.is_fresh(&session(1), &with(&[&new])));
}

#[tokio::test(start_paused = true)]
async fn the_map_is_bounded_and_gives_up_the_oldest() {
    let t = FreshTokens::default();
    let first = grant(&t, 0);
    tokio::time::advance(Duration::from_millis(1)).await;
    let second = grant(&t, 1);
    tokio::time::advance(Duration::from_millis(1)).await;
    for n in 2..MAX_SESSIONS {
        grant(&t, n);
    }
    assert_eq!(t.entries().len(), MAX_SESSIONS);
    assert!(t.is_fresh(&session(0), &with(&[&first])), "all fit");
    // A session that has one takes no other's place.
    grant(&t, 2);
    assert!(t.is_fresh(&session(0), &with(&[&first])));
    grant(&t, MAX_SESSIONS);
    assert_eq!(t.entries().len(), MAX_SESSIONS);
    assert!(!t.is_fresh(&session(0), &with(&[&first])));
    assert!(t.is_fresh(&session(1), &with(&[&second])));
    // Those that are over go with the next check.
    tokio::time::advance(Duration::from_secs(600)).await;
    grant(&t, 7);
    assert_eq!(t.entries().len(), 1);
}

/// The logins of one user, however many, take only the places of that user.
#[tokio::test(start_paused = true)]
async fn a_user_with_many_logins_pushes_out_only_their_own_checks() {
    let t = FreshTokens::default();
    let (admin, viewer) = (UserId::new(1).unwrap(), UserId::new(2).unwrap());
    let admins = t.grant(&session(0), admin).unwrap().fresh_token;
    let mut viewers = Vec::new();
    for n in 1..=MAX_SESSIONS + 1 {
        tokio::time::advance(Duration::from_millis(1)).await;
        viewers.push((n, t.grant(&session(n), viewer).unwrap().fresh_token));
    }
    assert!(t.is_fresh(&session(0), &with(&[&admins])));
    assert_eq!(t.entries().len(), 1 + MAX_SESSIONS_PER_USER);
    // The newest eight are left.
    let kept = |(n, token): &&(usize, String)| t.is_fresh(&session(*n), &with(&[token]));
    let kept: Vec<usize> = viewers.iter().filter(kept).map(|(n, _)| *n).collect();
    let newest: Vec<usize> = (MAX_SESSIONS - 6..=MAX_SESSIONS + 1).collect();
    assert_eq!(kept, newest);
}

#[tokio::test(start_paused = true)]
async fn the_server_keeps_no_token_and_debug_shows_none() {
    let t = FreshTokens::default();
    let check = t.grant(&session(1), user(1)).unwrap();
    assert_eq!(format!("{check:?}"), "FreshCheck(<redacted>)");
    let raw = URL_SAFE_NO_PAD.decode(&check.fresh_token).unwrap();
    let kept = t.entries().values().next().unwrap().token_sha256;
    assert_ne!(kept.as_slice(), raw);
    assert_eq!(kept.as_slice(), Sha256::digest(raw).as_slice());
}
