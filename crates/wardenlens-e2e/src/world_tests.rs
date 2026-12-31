//! Unit tests of `world`.

use secrecy::SecretString;
use wardenlens_api::verify_stored;
use wardenlens_core::auth_store::UserAdmin;
use wardenlens_core::session::SessionLimits;

use super::*;

/// Days from 1970-01-01 to a civil date (Howard Hinnant's algorithm): an oracle that does not share code
/// with the constant it checks.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn digest(n: u8) -> SessionDigest {
    SessionDigest::from_bytes([n; 32])
}

fn session_for(user: UserId, n: u8) -> SessionRecord {
    SessionRecord::start(
        digest(n),
        user,
        UnixMs::new(START_UNIX_MS).unwrap(),
        &SessionLimits::DEFAULT,
    )
    .unwrap()
}

#[test]
fn the_clock_starts_at_2026_01_15_12_00_00_utc() {
    assert_eq!(
        START_UNIX_MS,
        (days_from_civil(2026, 1, 15) * 86_400 + 12 * 3600) * 1000
    );
    assert_eq!(
        World::new().now(),
        Timestamp::from_unix_millis(START_UNIX_MS)
    );
}

#[test]
fn the_clock_moves_only_when_the_test_advances_it_and_by_exactly_that_much() {
    let w = World::new();
    assert_eq!(w.now(), w.now(), "reading the clock does not move it");
    w.advance(Duration::ZERO);
    assert_eq!(w.now(), Timestamp::from_unix_millis(START_UNIX_MS));
    w.advance(Duration::from_millis(1));
    assert_eq!(w.now(), Timestamp::from_unix_millis(START_UNIX_MS + 1));
    w.advance(Duration::from_secs(300));
    assert_eq!(
        w.now(),
        Timestamp::from_unix_millis(START_UNIX_MS + 300_001)
    );
    // Sub-millisecond parts are dropped, not rounded up.
    w.advance(Duration::from_micros(999));
    assert_eq!(
        w.now(),
        Timestamp::from_unix_millis(START_UNIX_MS + 300_001)
    );
}

#[test]
fn a_duration_too_big_for_the_clock_pins_it_and_never_wraps_into_the_past() {
    let w = World::new();
    w.advance(Duration::MAX);
    assert_eq!(w.now(), Timestamp::from_unix_millis(i64::MAX));
    w.advance(Duration::from_secs(1));
    assert_eq!(w.now(), Timestamp::from_unix_millis(i64::MAX));
}

#[test]
fn the_router_clock_is_the_worlds_clock_and_clones_share_it() {
    let w = World::new();
    let clone = w.clone();
    let clock = w.clock();
    clone.advance(Duration::from_secs(5));
    assert_eq!(w.now(), Timestamp::from_unix_millis(START_UNIX_MS + 5000));
    assert_eq!(clock.now(), w.now());
}

#[test]
fn two_worlds_share_nothing() {
    let a = World::new().with_user("viewer-1", Role::Viewer).unwrap();
    let b = World::new();
    a.advance(Duration::from_secs(60));
    a.allow_ice_port(3478);
    assert_eq!(b.now(), Timestamp::from_unix_millis(START_UNIX_MS));
    assert_eq!(b.user_count(), 0);
    assert!(b.ice.snapshot().is_empty());
}

// ---- users ----

#[tokio::test]
async fn a_seeded_user_has_the_synthetic_hash_and_its_password_verifies_for_real() {
    let w = World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_user("admin-1", Role::Admin)
        .unwrap();
    let users = UserStore::list(&w).await.unwrap();
    assert_eq!(users.len(), 2);
    assert_eq!(users[0].id, UserId::new(1).unwrap());
    assert_eq!(users[1].id, UserId::new(2).unwrap());
    assert_eq!(users[0].name.as_str(), "viewer-1");
    assert_eq!(users[0].role, Role::Viewer);
    assert_eq!(users[1].role, Role::Admin);
    for u in &users {
        assert_eq!(u.password_hash.expose(), phc());
        assert!(!u.disabled);
        assert!(verify_stored(
            &u.password_hash,
            &SecretString::from(password().to_owned())
        ));
        assert!(!verify_stored(
            &u.password_hash,
            &SecretString::from("not the password".to_owned())
        ));
    }
}

#[test]
fn the_password_and_the_phc_are_the_committed_files_with_one_line_ending_removed() {
    assert_eq!(password(), "synthetic-e2e-password-1");
    assert!(
        phc().starts_with("$argon2id$v=19$m=65536,t=3,p=1$"),
        "{}",
        phc()
    );
    assert!(!phc().contains(['\n', '\r']));
    assert_eq!(PASSWORD_FILE, format!("{}\n", password()));
}

#[test]
fn one_line_ending_is_removed_and_nothing_else() {
    for (raw, want) in [
        ("pw\n", "pw"),
        ("pw\r\n", "pw"),
        ("pw", "pw"),
        ("pw\n\n", "pw\n"),
        ("pw\r\n\r\n", "pw\r\n"),
        (" a b \n", " a b "),
        ("pw\r", "pw\r"),
        ("", ""),
    ] {
        assert_eq!(one_line_ending_removed(raw), want, "{raw:?}");
    }
}

#[test]
fn a_user_seeded_twice_or_with_a_bad_name_is_a_named_error() {
    let w = World::new().with_user("viewer-1", Role::Viewer).unwrap();
    let err = w.clone().with_user("viewer-1", Role::Admin).unwrap_err();
    assert!(
        matches!(&err, Error::World(m) if m.contains("seeded twice")),
        "{err}"
    );
    for bad in ["", "has space", "a\u{0}b"] {
        let err = World::new().with_user(bad, Role::Viewer).unwrap_err();
        assert!(
            matches!(&err, Error::World(m) if m.contains("user name")),
            "{bad:?}: {err}"
        );
    }
    assert_eq!(w.user_count(), 1);
}

#[tokio::test]
async fn preferences_and_rehash_write_to_the_one_user_and_a_stale_old_hash_changes_nothing() {
    let w = World::new().with_user("viewer-1", Role::Viewer).unwrap();
    let id = UserId::new(1).unwrap();
    let prefs = UiPreferences::default();
    let (by, now) = (digest(1), UnixMs::new(START_UNIX_MS).unwrap());
    assert_eq!(
        w.set_preferences(&by, id, &prefs, now).await.unwrap(),
        ChangeOutcome::Changed
    );
    assert_eq!(
        w.set_preferences(&by, UserId::new(9).unwrap(), &prefs, now)
            .await
            .unwrap(),
        ChangeOutcome::NotFound
    );
    let name = Username::parse("viewer-1").unwrap();
    let old = PasswordHash::new(phc()).unwrap();
    let new = PasswordHash::new("$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHQ$aGFzaGhhc2g").unwrap();
    assert_eq!(
        w.rehash_password(&name, &new, &new).await.unwrap(),
        ChangeOutcome::NotFound,
        "the stored hash is not `old`"
    );
    assert_eq!(
        w.rehash_password(&name, &old, &new).await.unwrap(),
        ChangeOutcome::Changed
    );
    assert_eq!(
        UserStore::find(&w, id)
            .await
            .unwrap()
            .unwrap()
            .password_hash
            .expose(),
        new.expose()
    );
}

// ---- sessions ----

#[tokio::test]
async fn a_login_inserts_a_session_and_a_changed_or_disabled_user_inserts_nothing() {
    let w = World::new().with_user("viewer-1", Role::Viewer).unwrap();
    let id = UserId::new(1).unwrap();
    let t0 = UnixMs::new(START_UNIX_MS).unwrap();
    let login = |n: u8, changed: UnixMs, revoke: Option<SessionDigest>| LoginInsert {
        session: session_for(id, n),
        expected_password_changed_at: changed,
        revoke,
    };
    assert_eq!(
        SessionStore::insert_for_login(&w, &login(1, t0, None), t0)
            .await
            .unwrap(),
        InsertOutcome::Inserted
    );
    assert_eq!(w.session_count(), 1);
    // The password changed since the verify.
    let later = UnixMs::new(START_UNIX_MS + 1).unwrap();
    assert_eq!(
        SessionStore::insert_for_login(&w, &login(2, later, None), t0)
            .await
            .unwrap(),
        InsertOutcome::UserChanged
    );
    assert_eq!(w.session_count(), 1);
    // A login that revokes the presented session replaces it.
    assert_eq!(
        SessionStore::insert_for_login(&w, &login(3, t0, Some(digest(1))), t0)
            .await
            .unwrap(),
        InsertOutcome::Inserted
    );
    assert_eq!(w.session_count(), 1);
    assert!(SessionStore::find(&w, &digest(1)).await.unwrap().is_none());
    assert!(SessionStore::find(&w, &digest(3)).await.unwrap().is_some());
    assert!(SessionStore::delete(&w, &digest(3)).await.unwrap());
    assert!(
        !SessionStore::delete(&w, &digest(3)).await.unwrap(),
        "already gone"
    );
    assert_eq!(w.session_count(), 0);
}

#[tokio::test]
async fn last_seen_only_moves_forward_and_a_missing_session_is_not_recreated() {
    let w = World::new().with_user("viewer-1", Role::Viewer).unwrap();
    let id = UserId::new(1).unwrap();
    let t0 = UnixMs::new(START_UNIX_MS).unwrap();
    let login = LoginInsert {
        session: session_for(id, 1),
        expected_password_changed_at: t0,
        revoke: None,
    };
    SessionStore::insert_for_login(&w, &login, t0)
        .await
        .unwrap();
    let ahead = UnixMs::new(START_UNIX_MS + 10_000).unwrap();
    let behind = UnixMs::new(START_UNIX_MS - 10_000).unwrap();
    let usage = |n: u8, at: UnixMs| SessionUse {
        digest: digest(n),
        at,
        ends_at: UnixMs::new(at.as_i64() + 1_000_000).unwrap(),
    };
    w.flush_last_seen(&[usage(1, ahead), usage(2, ahead)])
        .await
        .unwrap();
    let rec = SessionStore::find(&w, &digest(1)).await.unwrap().unwrap();
    assert_eq!(rec.last_seen, ahead);
    w.flush_last_seen(&[usage(1, behind)]).await.unwrap();
    assert_eq!(
        SessionStore::find(&w, &digest(1))
            .await
            .unwrap()
            .unwrap()
            .last_seen,
        ahead,
        "never back"
    );
    assert!(SessionStore::find(&w, &digest(2)).await.unwrap().is_none());
    assert_eq!(w.prune_expired(ahead).await.unwrap(), 0);
}

// ---- cameras and the other ports ----

#[tokio::test]
async fn seeded_cameras_are_listed_and_found_and_a_duplicate_is_refused() {
    let w = World::new()
        .with_camera("cam-a", "Synthetic camera A")
        .unwrap()
        .with_camera("cam-b", "Synthetic camera B")
        .unwrap();
    let list = CameraDirectory::list(&w).await.unwrap();
    assert_eq!(list.len(), 2);
    let a = CameraId::new("cam-a").unwrap();
    let found = CameraDirectory::get(&w, &a).await.unwrap().unwrap();
    assert_eq!(found.id(), &a);
    assert!(
        CameraDirectory::get(&w, &CameraId::new("cam-z").unwrap())
            .await
            .unwrap()
            .is_none()
    );
    let err = w.clone().with_camera("cam-a", "again").unwrap_err();
    assert!(
        matches!(&err, Error::World(m) if m.contains("seeded twice")),
        "{err}"
    );
    let err = World::new().with_camera("", "x").unwrap_err();
    assert!(
        matches!(&err, Error::World(m) if m.contains("camera id")),
        "{err}"
    );
    let err = World::new().with_camera("cam-a", "").unwrap_err();
    assert!(
        matches!(&err, Error::World(m) if m.contains("camera name")),
        "{err}"
    );
}

#[tokio::test]
async fn the_other_ports_answer_with_nothing_and_no_token_exists() {
    let w = World::new();
    let id = CameraId::new("cam-a").unwrap();
    assert!(CameraStatus::status(&w, &id).await.is_none());
    assert!(w.snapshot().await.is_ok());
    let page = SegmentLister::list(
        &w,
        &id,
        Timestamp::from_unix_millis(0),
        Timestamp::from_unix_millis(1),
        10,
        None,
    )
    .await
    .unwrap();
    assert!(page.items.is_empty());
    let token = wardenlens_api::token::Token::generate().unwrap();
    assert!(TokenStore::find(&w, token.id()).await.unwrap().is_none());
}

// ---- ICE ports ----

#[test]
fn ice_ports_are_empty_by_default_and_the_worlds_registrations_are_the_browsers_list() {
    let w = World::new();
    assert!(w.ice.snapshot().is_empty());
    assert!(w.ice_ports().snapshot().is_empty());
    w.allow_ice_port(3478);
    // The list handed to a browser's layers is the world's own: registrations made before launch count.
    let layers = crate::Layers::with_ice_ports(w.ice_ports());
    assert_eq!(
        layers
            .ice_ports()
            .snapshot()
            .into_iter()
            .collect::<Vec<_>>(),
        [3478]
    );
    w.allow_ice_port(40000);
    assert_eq!(
        layers
            .ice_ports()
            .snapshot()
            .into_iter()
            .collect::<Vec<_>>(),
        [3478, 40000],
        "one list, not a copy"
    );
}

#[tokio::test]
async fn a_camera_with_a_sub_stream_has_one_and_the_plain_one_does_not() {
    let w = World::new()
        .with_camera("cam-main", "Main only")
        .unwrap()
        .with_camera_and_sub("cam-sub", "With sub")
        .unwrap();
    let get = |id: &str| {
        let w = w.clone();
        let id = CameraId::new(id).unwrap();
        async move { CameraDirectory::get(&w, &id).await.unwrap().unwrap() }
    };
    assert!(get("cam-main").await.streams().sub.is_none());
    assert!(get("cam-sub").await.streams().sub.is_some());
    // The same rules as `with_camera`: a duplicate id and a bad name are refused.
    let err = w
        .clone()
        .with_camera_and_sub("cam-sub", "again")
        .unwrap_err();
    assert!(
        matches!(&err, Error::World(m) if m.contains("seeded twice")),
        "{err}"
    );
    let err = World::new().with_camera_and_sub("cam-a", "").unwrap_err();
    assert!(
        matches!(&err, Error::World(m) if m.contains("camera name")),
        "{err}"
    );
}

#[test]
fn the_401_switch_matches_the_exact_path_only_and_only_once_set() {
    let w = World::new();
    assert!(!w.answers_401("/api/v1/me/preferences"), "off by default");
    w.answer_401_on("/api/v1/me/preferences");
    // The path alone: a query is not part of it, and neither a longer path nor a sibling or a prefix is.
    for (path, hit) in [
        ("/api/v1/me/preferences", true),
        ("/api/v1/me/preferences/x", false),
        ("/api/v1/me", false),
        ("/api/v1/cameras", false),
        ("/api/v1/me/preferences2", false),
    ] {
        assert_eq!(w.answers_401(path), hit, "{path}");
    }
    // Every clone is the same world.
    assert!(w.clone().answers_401("/api/v1/me/preferences"));
}

#[test]
fn a_401_once_is_used_up_by_its_exact_path() {
    let w = World::new();
    w.answer_401_once_on("/api/v1/cameras");
    assert!(!w.answers_401("/api/v1/cameras/x"));
    assert!(w.clone().answers_401("/api/v1/cameras"));
    assert!(!w.answers_401("/api/v1/cameras"));
}

#[test]
fn only_a_seeded_user_can_be_marked() {
    let w = World::new().with_user("viewer-1", Role::Viewer).unwrap();
    assert!(!w.must_change_password("nobody"));
    assert!(w.must_change_password("viewer-1"));
    assert!(lock(&w.db).users[0].must_change_password);
}

#[test]
fn the_csrf_failed_switch_answers_one_request_per_arming_and_only_on_the_exact_path() {
    let w = World::new();
    assert!(!w.take_csrf_failed("/api/v1/cameras"), "off by default");
    w.answer_csrf_failed_once_on("/api/v1/cameras");
    assert!(!w.take_csrf_failed("/api/v1/cameras/x"), "an exact path");
    assert!(!w.take_csrf_failed("/api/v1"), "an exact path");
    assert!(w.clone().take_csrf_failed("/api/v1/cameras"), "armed");
    assert!(!w.take_csrf_failed("/api/v1/cameras"), "once");
    w.answer_csrf_failed_once_on("/api/v1/cameras");
    w.answer_csrf_failed_once_on("/api/v1/cameras");
    assert!(w.take_csrf_failed("/api/v1/cameras"));
    assert!(w.take_csrf_failed("/api/v1/cameras"));
    assert!(
        !w.take_csrf_failed("/api/v1/cameras"),
        "two armings, two answers"
    );
}

#[tokio::test]
async fn failing_revalidation_fails_only_the_authenticated_lookup_and_only_while_it_is_on() {
    let w = World::new().with_user("viewer-1", Role::Viewer).unwrap();
    let t0 = UnixMs::new(START_UNIX_MS).unwrap();
    let login = LoginInsert {
        session: session_for(UserId::new(1).unwrap(), 1),
        expected_password_changed_at: t0,
        revoke: None,
    };
    SessionStore::insert_for_login(&w, &login, t0)
        .await
        .unwrap();
    let found = async |w: &World| SessionStore::find_authenticated(w, &digest(1)).await;
    assert!(found(&w).await.unwrap().is_some(), "off by default");
    w.fail_session_revalidation(true);
    assert!(matches!(
        found(&w.clone()).await,
        Err(AuthStoreError::Unavailable)
    ));
    assert!(
        SessionStore::find(&w, &digest(1)).await.unwrap().is_some(),
        "a request's own lookup is untouched"
    );
    w.fail_session_revalidation(false);
    assert!(found(&w).await.unwrap().is_some(), "off again");
}

#[test]
fn rotating_the_csrf_key_is_off_by_default_shared_by_clones_and_idempotent() {
    let w = World::new();
    assert!(!w.csrf_rotated());
    w.clone().rotate_csrf_key();
    assert!(w.csrf_rotated(), "every clone is the same world");
    w.rotate_csrf_key();
    assert!(w.csrf_rotated());
}

// ---- #485: a seeded connection status ----

fn offline_link(kind: wardenlens_core::connection::FailureKind) -> LinkStatus {
    LinkStatus {
        state: wardenlens_core::camera::LinkState::Degraded(kind),
        since: Timestamp::from_unix_millis(START_UNIX_MS - 3_600_000),
        last_failure: None,
        attempts: 3,
    }
}

#[tokio::test]
async fn a_seeded_link_is_served_for_its_camera_only_and_a_second_one_replaces_it() {
    use wardenlens_core::connection::FailureKind;
    let a = CameraId::new("cam-a").unwrap();
    let b = CameraId::new("cam-b").unwrap();
    let w = World::new()
        .with_camera("cam-a", "cam-a")
        .unwrap()
        .with_camera("cam-b", "cam-b")
        .unwrap();
    assert_eq!(w.status(&a).await, None, "no link: not supervised");
    let w = w
        .with_link("cam-a", offline_link(FailureKind::Timeout))
        .unwrap();
    assert_eq!(w.status(&a).await, Some(offline_link(FailureKind::Timeout)));
    assert_eq!(w.status(&b).await, None, "another camera has none");
    let w = w
        .with_link("cam-a", offline_link(FailureKind::Auth))
        .unwrap();
    assert_eq!(w.status(&a).await, Some(offline_link(FailureKind::Auth)));
    assert_eq!(lock(&w.db).links.len(), 1, "replaced, not appended");
}

#[tokio::test]
async fn an_event_source_is_recorded_for_the_named_camera_only() {
    use wardenlens_core::events::EventSource;
    let w = World::new()
        .with_camera("cam-a", "A")
        .unwrap()
        .with_camera("cam-b", "B")
        .unwrap()
        .with_event_source("cam-b")
        .unwrap();
    let sources: Vec<_> = CameraDirectory::list(&w)
        .await
        .unwrap()
        .iter()
        .map(wardenlens_core::camera::Camera::event_source)
        .collect();
    assert_eq!(sources, [None, Some(EventSource::Onvif)]);
    let e = w.with_event_source("cam-z").unwrap_err().to_string();
    assert!(e.contains("cam-z is not seeded"), "{e}");
}

#[tokio::test]
async fn the_storage_and_remote_state_are_the_initial_ones_until_seeded() {
    use wardenlens_core::remote::{RemoteState, RemoteStatus as _};
    use wardenlens_core::storage::{StorageSnapshot, StorageStatus as _};
    let w = World::new();
    assert_eq!(w.snapshot().await.unwrap(), StorageSnapshot::initial());
    assert_eq!(w.remote_status().current(), RemoteState::Unknown);
    let mut seeded = StorageSnapshot::initial();
    seeded.quarantined_total = 7;
    let w = w.with_storage(seeded).with_remote(RemoteState::Up);
    assert_eq!(w.clone().snapshot().await.unwrap(), seeded);
    assert_eq!(w.remote_status().current(), RemoteState::Up);
}

#[test]
fn a_link_for_a_camera_that_is_not_seeded_or_not_an_id_is_refused() {
    use wardenlens_core::connection::FailureKind;
    let w = World::new().with_camera("cam-a", "cam-a").unwrap();
    let e = w
        .clone()
        .with_link("cam-z", offline_link(FailureKind::Other))
        .unwrap_err()
        .to_string();
    assert!(e.contains("cam-z is not seeded"), "{e}");
    assert!(w.with_link("", offline_link(FailureKind::Other)).is_err());
}

/// #570: the capabilities route is described as HTTP/2 only after the switch, and every clone of the world sees it.
#[test]
fn the_h2_description_is_off_until_switched_and_shared_by_clones() {
    let w = World::new();
    assert!(!w.describes_h2());
    w.clone().describe_connections_as_h2();
    assert!(w.describes_h2(), "every clone is the same world");
}

/// The `503` switch is per exact path and shared by clones.
#[test]
fn a_503_is_answered_for_the_exact_path_only() {
    let w = World::new();
    assert!(!w.answers_503("/a"));
    w.clone().answer_503_on("/a");
    assert!(w.answers_503("/a"));
    assert!(!w.answers_503("/a/b"));
    assert!(!w.answers_503("/"));
}

/// #724: a world runs the default clip limits until a test sets others, and the other limits are the world's (not a global).
#[test]
fn the_clip_limits_are_the_defaults_until_a_test_sets_them() {
    let limits = wardenlens_core::live::ClipLimits::default()
        .with_recap(30, 900)
        .unwrap();
    assert_eq!(
        World::new().clip_limits(),
        wardenlens_core::live::ClipLimits::default()
    );
    assert_eq!(World::new().with_clip_limits(limits).clip_limits(), limits);
    assert_eq!(
        World::new()
            .with_clip_limits(limits)
            .clip_limits()
            .recap_window_secs(),
        900
    );
    assert_eq!(World::new().clip_limits().recap_window_secs(), 600);
}
