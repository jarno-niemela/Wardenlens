//! Snapshot test (#280, ADR 0004 section 3): the served `OpenAPI` document, pretty-printed with
//! sorted keys and a trailing newline, must equal `docs/openapi.json` byte for byte.
//!
//! Run with `WARDENLENS_BLESS=1` (exactly `1`) to rewrite the file; without it this test never
//! writes. The document is fetched through the public `router`, so the snapshot is what a client
//! with a token sees.
#![expect(clippy::unwrap_used, reason = "test code")]

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::Value;
use tower::ServiceExt as _;
mod common;

use wardenlens_api::token::Token;
use wardenlens_api::{CsrfKey, SessionConfig, SessionPorts, router_with_sessions};
use wardenlens_core::auth_store::{
    AddUserError, AuthStoreError, ChangeOutcome, NewUser, SessionStore, UserAdmin, UserStore,
};
use wardenlens_core::camera::{
    Camera, CameraDirectory, CameraId, CameraStatus, DirectoryError, LinkStatus,
};
use wardenlens_core::config::Environment;
use wardenlens_core::preferences::UiPreferences;
use wardenlens_core::session::{
    InsertOutcome, LoginInsert, SessionDigest, SessionLimits, SessionRecord, SessionUse,
};
use wardenlens_core::storage::{StorageSnapshot, StorageStatus, StorageStatusError};
use wardenlens_core::time::{Clock, Timestamp, UnixMs};
use wardenlens_core::token_store::{TokenId, TokenRecord, TokenStore, TokenStoreError};
use wardenlens_core::user::{PasswordHash, Role, UserId, UserRecord, Username};

#[derive(Default)]
struct Store(Mutex<HashMap<String, TokenRecord>>);

impl TokenStore for Store {
    fn find(
        &self,
        id: &TokenId,
    ) -> impl Future<Output = Result<Option<TokenRecord>, TokenStoreError>> + Send {
        let out = self
            .0
            .lock()
            .map(|m| m.get(id.as_str()).cloned())
            .map_err(|_| TokenStoreError::Failed);
        std::future::ready(out)
    }
}

struct NoDir;

impl CameraDirectory for NoDir {
    fn list(&self) -> impl Future<Output = Result<Vec<Camera>, DirectoryError>> + Send {
        std::future::ready(Ok(Vec::new()))
    }
    fn get(
        &self,
        _id: &CameraId,
    ) -> impl Future<Output = Result<Option<Camera>, DirectoryError>> + Send {
        std::future::ready(Ok(None))
    }
}

struct NoStatus;

impl CameraStatus for NoStatus {
    fn status(&self, _id: &CameraId) -> impl Future<Output = Option<LinkStatus>> + Send {
        std::future::ready(None)
    }
}

struct NoStorage;

impl StorageStatus for NoStorage {
    fn snapshot(&self) -> impl Future<Output = Result<StorageSnapshot, StorageStatusError>> + Send {
        std::future::ready(Ok(StorageSnapshot::initial()))
    }
}

/// Users and sessions the document test never reads: the routes are documented, not exercised.
struct NoUsers;

#[expect(
    clippy::unused_async_trait_impl,
    reason = "an in-memory stub of an async port"
)]
impl UserStore for NoUsers {
    async fn list(&self) -> Result<Vec<UserRecord>, AuthStoreError> {
        Ok(Vec::new())
    }
    async fn find(&self, _: UserId) -> Result<Option<UserRecord>, AuthStoreError> {
        Ok(None)
    }
    async fn set_preferences(
        &self,
        _: &SessionDigest,
        _: UserId,
        _: &UiPreferences,
        _: UnixMs,
    ) -> Result<ChangeOutcome, AuthStoreError> {
        Ok(ChangeOutcome::NotFound)
    }
}

#[expect(
    clippy::unused_async_trait_impl,
    reason = "an in-memory stub of an async port"
)]
impl UserAdmin for NoUsers {
    async fn add(
        &self,
        _: &wardenlens_core::user_change::Actor,
        _: &NewUser,
    ) -> Result<UserId, AddUserError> {
        Err(AddUserError::Full)
    }
    async fn change(
        &self,
        _: &wardenlens_core::user_change::Actor,
        _: &wardenlens_core::user_change::UserRef,
        _: &wardenlens_core::user_change::UserChange,
        _: UnixMs,
    ) -> Result<
        wardenlens_core::user_change::UserChangeOutcome,
        wardenlens_core::user_change::UserChangeError,
    > {
        Ok(wardenlens_core::user_change::UserChangeOutcome::NotFound)
    }
    async fn change_own_password(
        &self,
        _: &SessionDigest,
        _: &wardenlens_core::user_change::OwnPassword,
        _: UnixMs,
    ) -> Result<InsertOutcome, AuthStoreError> {
        Ok(InsertOutcome::UserChanged)
    }
    async fn rehash_password(
        &self,
        _: &Username,
        _: &PasswordHash,
        _: &PasswordHash,
    ) -> Result<ChangeOutcome, AuthStoreError> {
        Ok(ChangeOutcome::NotFound)
    }
}

struct NoSessions;

#[expect(
    clippy::unused_async_trait_impl,
    reason = "an in-memory stub of an async port"
)]
impl SessionStore for NoSessions {
    async fn find(&self, _: &SessionDigest) -> Result<Option<SessionRecord>, AuthStoreError> {
        Ok(None)
    }
    async fn insert_for_login(
        &self,
        _: &LoginInsert,
        _: UnixMs,
    ) -> Result<InsertOutcome, AuthStoreError> {
        Ok(InsertOutcome::UserChanged)
    }
    async fn delete(&self, _: &SessionDigest) -> Result<bool, AuthStoreError> {
        Ok(false)
    }
    async fn flush_last_seen(&self, _: &[SessionUse]) -> Result<(), AuthStoreError> {
        Ok(())
    }
    async fn count_active(
        &self,
        _: UnixMs,
    ) -> Result<Vec<(wardenlens_core::user::UserId, u32)>, AuthStoreError> {
        Ok(Vec::new())
    }
    async fn prune_expired(&self, _: UnixMs) -> Result<u64, AuthStoreError> {
        Ok(0)
    }
}

struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_unix_millis(1_700_000_000_000)
    }
}

fn app() -> (Router, String) {
    let store = Store::default();
    let token = Token::generate().unwrap();
    store.0.lock().unwrap().insert(
        token.id().to_string(),
        TokenRecord {
            digest: token.secret().digest(),
            revoked: false,
            role: Role::Viewer,
        },
    );
    (
        router_with_sessions(
            Arc::new(store),
            NoDir,
            NoStatus,
            NoStorage,
            common::NoLister,
            wardenlens_core::storage::MemorySegmentFiles::new(),
            SessionPorts {
                users: NoUsers,
                sessions: NoSessions,
                config: SessionConfig {
                    limits: SessionLimits::DEFAULT,
                    allowed_origins: Vec::new(),
                    secure_origin: false,
                    tls: false,
                    environment: Environment::Production,
                    ui_bundle: None,
                    csrf_key: CsrfKey::from_bytes(&[0; 32]),
                },
                clock: Arc::new(FixedClock),
                ui: None,
            },
        )
        .unwrap(),
        format!("Bearer {}", token.expose()),
    )
}

/// The document as the API serves it.
async fn served_spec() -> Value {
    let (app, auth) = app();
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/openapi.json")
                .header(header::AUTHORIZATION, auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

/// Rebuilds `v` with every object's keys in sorted order, so the output does not depend on the
/// map implementation `serde_json` was compiled with. With the default (sorted) map this is an
/// identity, so an identity mutant is equivalent unless `preserve_order` is enabled somewhere in
/// the build; `canonical_output_is_hand_sorted` pins the exact sorted text regardless.
fn canonical(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort_unstable();
            Value::Object(
                keys.into_iter()
                    .map(|k| (k.clone(), canonical(&m[k])))
                    .collect(),
            )
        }
        Value::Array(a) => Value::Array(a.iter().map(canonical).collect()),
        other => other.clone(),
    }
}

/// Pretty JSON, sorted keys, one trailing newline.
fn render(v: &Value) -> String {
    let mut s = serde_json::to_string_pretty(&canonical(v)).unwrap();
    s.push('\n');
    s
}

fn snapshot_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/openapi.json")
}

const WINDOW: usize = 120;

/// Up to `WINDOW` chars of `line` centred on char column `col`, control characters escaped
/// (a CRLF-only difference shows as `\r`), cut on char boundaries.
fn window(line: Option<&&str>, col: usize) -> String {
    let Some(line) = line else {
        return "<end of file>".to_owned();
    };
    let start = col.saturating_sub(WINDOW / 2);
    let chars: String = line.chars().skip(start).take(WINDOW).collect();
    let lead = if start > 0 { "..." } else { "" };
    format!("{lead}{}", chars.escape_debug())
}

/// `None` when equal; otherwise a short hint naming the first differing line, the window around
/// the first differing column and the bless command. It never contains the whole document.
fn diff_hint(committed: &str, actual: &str) -> Option<String> {
    if committed == actual {
        return None;
    }
    let c: Vec<&str> = committed.split('\n').collect();
    let a: Vec<&str> = actual.split('\n').collect();
    (0..c.len().max(a.len())).find_map(|i| {
        let (cl, al) = (c.get(i), a.get(i));
        (cl != al).then(|| {
            let col = match (cl, al) {
                (Some(x), Some(y)) => x.chars().zip(y.chars()).take_while(|(p, q)| p == q).count(),
                _ => 0,
            };
            format!(
                "docs/openapi.json differs from the served spec at line {}, column {}:\n  committed: {}\n  served:    {}\n\
                 If the change is intended, run `WARDENLENS_BLESS=1 cargo test -p wardenlens-api --test openapi_snapshot` and commit docs/openapi.json.",
                i.saturating_add(1),
                col.saturating_add(1),
                window(cl, col),
                window(al, col)
            )
        })
    })
}

/// `NamedTempFile::new_in` creates the temp file exclusively (no symlink following, unique
/// name) and removes it on failure; `persist` renames it over `path`.
fn write_atomic(path: &Path, content: &str) {
    use std::io::Write as _;
    let dir = path.parent().unwrap();
    let mut tmp = tempfile::NamedTempFile::new_in(dir).unwrap();
    tmp.write_all(content.as_bytes()).unwrap();
    tmp.persist(path).unwrap();
}

fn bless_requested(var: Option<&std::ffi::OsStr>) -> bool {
    var == Some(std::ffi::OsStr::new("1"))
}

/// Compares `actual` with the file at `path`. With `bless` the file is rewritten first. Returns
/// the failure message instead of panicking so the wiring can be tested.
fn check(path: &Path, actual: &str, bless: bool) -> Result<(), String> {
    if bless {
        write_atomic(path, actual);
    }
    let committed = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read docs/openapi.json ({e}); run with WARDENLENS_BLESS=1"))?;
    diff_hint(&committed, actual).map_or(Ok(()), Err)
}

#[tokio::test]
async fn committed_spec_matches_served_spec_byte_for_byte() {
    let actual = render(&served_spec().await);
    let bless = bless_requested(std::env::var_os("WARDENLENS_BLESS").as_deref());
    if let Err(hint) = check(&snapshot_path(), &actual, bless) {
        panic!("{hint}");
    }
}

#[test]
fn check_without_bless_fails_on_mismatch_and_never_writes() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("openapi.json");
    std::fs::write(&p, "{\n  \"a\": 1\n}\n").unwrap();
    let err = check(&p, "{\n  \"a\": 2\n}\n", false).unwrap_err();
    assert!(
        err.contains("line 2") && err.contains("WARDENLENS_BLESS=1"),
        "{err}"
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"{\n  \"a\": 1\n}\n");
    assert!(check(&d.path().join("missing.json"), "x\n", false).is_err());
}

#[test]
fn check_without_bless_accepts_a_matching_file() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("openapi.json");
    std::fs::write(&p, "same\n").unwrap();
    assert_eq!(check(&p, "same\n", false), Ok(()));
    assert!(check(&p, "same", false).is_err());
}

#[test]
fn check_with_bless_rewrites_and_succeeds() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("openapi.json");
    std::fs::write(&p, "old\n").unwrap();
    assert_eq!(check(&p, "new\n", true), Ok(()));
    assert_eq!(std::fs::read(&p).unwrap(), b"new\n");
    // Blessing creates a missing file too.
    let q = d.path().join("fresh.json");
    assert_eq!(check(&q, "x\n", true), Ok(()));
    assert_eq!(std::fs::read(&q).unwrap(), b"x\n");
}

#[test]
fn hint_is_centred_escaped_and_bounded() {
    let prefix = "a".repeat(500);
    let h = diff_hint(&format!("{prefix}X\r\n"), &format!("{prefix}X\n")).unwrap();
    assert!(h.contains("column 502"), "{h}");
    assert!(h.contains("\\r"), "{h}");
    assert!(h.len() < 800, "{}", h.len());
    // Multi-byte chars: no panic, cut on char boundaries, bounded.
    let wide = "\u{10FFFF}".repeat(300);
    let h = diff_hint(&format!("{wide}x"), &format!("{wide}y")).unwrap();
    assert!(h.len() < 5000, "{}", h.len());
}

#[tokio::test]
async fn serialisation_is_stable_and_keys_are_sorted() {
    let spec = served_spec().await;
    let a = render(&spec);
    assert_eq!(a, render(&spec));
    assert_eq!(a, render(&served_spec().await));
    assert!(a.ends_with("}\n") && !a.ends_with("\n\n"));
    // Reversing the insertion order of a map must not change the output.
    let v: Value = serde_json::from_str(r#"{"b":{"y":1,"x":2},"a":[{"d":1,"c":2}]}"#).unwrap();
    let w: Value = serde_json::from_str(r#"{"a":[{"c":2,"d":1}],"b":{"x":2,"y":1}}"#).unwrap();
    assert_eq!(render(&v), render(&w));
    assert!(render(&v).find("\"a\"") < render(&v).find("\"b\""));
}

#[tokio::test]
async fn an_added_path_makes_the_comparison_fail_with_a_short_hint() {
    let spec = served_spec().await;
    let committed = render(&spec);
    assert!(diff_hint(&committed, &committed).is_none());
    let mut changed = spec.clone();
    changed["paths"]["/api/v1/dummy"] = serde_json::json!({"get": {"responses": {}}});
    let hint = diff_hint(&committed, &render(&changed)).unwrap();
    assert!(hint.contains("WARDENLENS_BLESS=1"), "{hint}");
    assert!(hint.contains("line "), "{hint}");
    assert!(
        hint.len() < 600,
        "hint must not dump the spec: {}",
        hint.len()
    );
}

#[test]
fn a_trailing_newline_or_missing_line_is_a_difference() {
    assert!(diff_hint("{}\n", "{}").is_some());
    assert!(diff_hint("{}", "{}\n").is_some());
    assert!(diff_hint("a\nb\n", "a\nc\n").unwrap().contains("line 2"));
}

#[test]
fn bless_only_when_exactly_one() {
    use std::ffi::OsStr;
    assert!(bless_requested(Some(OsStr::new("1"))));
    for v in ["", "0", "true", "11", " 1", "1 ", "yes"] {
        assert!(!bless_requested(Some(OsStr::new(v))), "{v:?}");
    }
    assert!(!bless_requested(None));
}

#[test]
fn write_atomic_replaces_the_file_and_leaves_no_temp() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("openapi.json");
    std::fs::write(&p, "old").unwrap();
    write_atomic(&p, "new\n");
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "new\n");
    assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
}

#[test]
fn canonical_output_is_hand_sorted() {
    let v: Value = serde_json::from_str(r#"{"b":{"y":1,"x":[{"d":1,"c":2}]},"a":null}"#).unwrap();
    let expected = "{\n  \"a\": null,\n  \"b\": {\n    \"x\": [\n      {\n        \"c\": 2,\n        \"d\": 1\n      }\n    ],\n    \"y\": 1\n  }\n}\n";
    assert_eq!(render(&v), expected);
}

// Adversary tests (#280 r1).
mod adversary {
    use super::*;

    /// A change past column 120 of a long line must still be visible in the hint; otherwise
    /// both sides print the same prefix and the hint points at nothing.
    #[test]
    fn hint_shows_a_difference_past_the_truncation_column() {
        let prefix = "a".repeat(200);
        let hint = diff_hint(&format!("{prefix}X\n"), &format!("{prefix}Y\n")).unwrap();
        let committed = hint.lines().find(|l| l.contains("committed:")).unwrap();
        let served = hint.lines().find(|l| l.contains("served:")).unwrap();
        assert_ne!(
            committed.trim_start_matches("  committed:").trim(),
            served.trim_start_matches("  served:").trim(),
            "{hint}"
        );
    }

    /// The committed spec has lines longer than the truncation column (descriptions).
    #[test]
    fn committed_spec_has_lines_longer_than_the_hint_column() {
        let s = std::fs::read_to_string(snapshot_path()).unwrap();
        assert!(s.lines().any(|l| l.chars().count() > 120));
    }

    /// Parsing the served body into a `Value` must be lossless: duplicate keys or lost
    /// precision would make the snapshot differ from what a client sees. Sorting keys does
    /// not change the compact length, so equal lengths are the oracle.
    #[tokio::test]
    async fn served_body_round_trips_through_value_without_loss() {
        let (app, auth) = app();
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/openapi.json")
                    .header(header::AUTHORIZATION, auth)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let raw = resp.into_body().collect().await.unwrap().to_bytes();
        let v: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(serde_json::to_vec(&v).unwrap().len(), raw.len());
        assert_eq!(render(&v), render(&served_spec().await));
    }

    /// Without a token the spec is not served (the snapshot test asserts 200 with one).
    #[tokio::test]
    async fn spec_is_refused_without_a_token() {
        let (app, _) = app();
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/openapi.json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    /// Deep nesting: arrays of objects inside objects inside arrays are all sorted, and an
    /// array's element order is kept.
    #[test]
    fn canonical_sorts_every_nested_object_and_keeps_array_order() {
        let v: Value =
            serde_json::from_str(r#"[{"z":[{"q":1,"p":[{"n":1,"m":2}]}],"y":0},[3,1,2]]"#).unwrap();
        let s = render(&v);
        let pos = |k: &str| s.find(&format!("\"{k}\"")).unwrap();
        assert!(pos("y") < pos("z") && pos("p") < pos("q") && pos("m") < pos("n"));
        let compact = serde_json::to_string(&canonical(&v)).unwrap();
        assert!(compact.ends_with("[3,1,2]]"), "{compact}");
    }

    /// A pre-existing symlink at the temp name must not redirect the write outside docs/.
    #[test]
    fn write_atomic_does_not_follow_a_planted_temp_symlink() {
        let d = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let victim = outside.path().join("victim");
        std::fs::write(&victim, "keep").unwrap();
        let p = d.path().join("openapi.json");
        std::fs::write(&p, "old").unwrap();
        let tmp = d
            .path()
            .join(format!(".openapi.json.tmp.{}", std::process::id()));
        std::os::unix::fs::symlink(&victim, &tmp).unwrap();
        let _ = std::panic::catch_unwind(|| write_atomic(&p, "new\n"));
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
        assert!(
            !std::fs::symlink_metadata(&p)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    /// A failed rename must not leave the temp file behind in docs/.
    #[test]
    fn write_atomic_leaves_no_temp_when_the_rename_fails() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("openapi.json");
        std::fs::create_dir(&p).unwrap();
        std::fs::write(p.join("x"), "x").unwrap();
        let r = std::panic::catch_unwind(|| write_atomic(&p, "new\n"));
        assert!(r.is_err());
        let names: Vec<_> = std::fs::read_dir(d.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 1, "{names:?}");
    }

    /// Bless with a value that only looks like 1 must not write; checked through `OsStr`
    /// forms a shell can produce.
    #[test]
    fn bless_refuses_lookalikes_and_non_utf8() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt as _;
        for v in ["1\n", "\u{0661}", "１", "1\0", "+1", "01"] {
            assert!(!bless_requested(Some(OsStr::new(v))), "{v:?}");
        }
        assert!(!bless_requested(Some(OsStr::from_bytes(b"1\xff"))));
    }
}

// Adversary tests (#280 r2).
mod adversary_r2 {
    use super::*;

    /// The window is bounded on the right too: a difference at the start of a very long line
    /// must not print the rest of the line.
    #[test]
    fn hint_is_bounded_when_the_line_continues_past_the_window() {
        let tail = "b".repeat(10_000);
        let h = diff_hint(&format!("X{tail}\n"), &format!("Y{tail}\n")).unwrap();
        assert!(h.contains("column 1"), "{h}");
        assert!(h.len() < 1_000, "{}", h.len());
    }

    /// Replacing by rename gives the path a new inode; an in-place rewrite would be torn for a
    /// concurrent reader. A hard link to the old file keeps the old bytes only after a rename.
    #[test]
    fn write_atomic_replaces_by_rename_not_in_place() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("openapi.json");
        std::fs::write(&p, "old\n").unwrap();
        let link = d.path().join("old-link");
        std::fs::hard_link(&p, &link).unwrap();
        write_atomic(&p, "new\n");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "new\n");
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "old\n");
    }

    const CHILD_DIR: &str = "WARDENLENS_ADV280_CHILD_DIR";

    /// Runs only when re-executed by `write_atomic_temp_is_created_beside_the_target`.
    #[test]
    fn write_atomic_child() {
        if let Some(dir) = std::env::var_os(CHILD_DIR) {
            write_atomic(&Path::new(&dir).join("openapi.json"), "child\n");
        }
    }

    /// The temp file must live in the target's directory, not in `TMPDIR`: docs/ and /tmp are
    /// often different filesystems, where a rename fails with EXDEV. Re-executes this binary with
    /// an unusable `TMPDIR`, so only a same-directory temp file can succeed.
    #[test]
    fn write_atomic_temp_is_created_beside_the_target() {
        let d = tempfile::tempdir().unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "adversary_r2::write_atomic_child",
                "--test-threads=1",
            ])
            .env(CHILD_DIR, d.path())
            .env("TMPDIR", d.path().join("no-such-dir"))
            .env_remove("WARDENLENS_BLESS")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        assert_eq!(
            std::fs::read_to_string(d.path().join("openapi.json")).unwrap(),
            "child\n"
        );
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
    }

    /// A BOM or other invisible prefix in the committed file is shown escaped, not as an
    /// identical-looking line.
    #[test]
    fn hint_escapes_an_invisible_difference() {
        let h = diff_hint("\u{feff}{}\n", "{}\n").unwrap();
        let committed = h.lines().find(|l| l.contains("committed:")).unwrap();
        assert!(committed.contains("\\u{feff}"), "{h}");
    }

    /// A committed file that is not UTF-8 is a failure with a message, not a panic.
    #[test]
    fn check_reports_a_non_utf8_snapshot() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("openapi.json");
        std::fs::write(&p, b"{\xff}\n").unwrap();
        let err = check(&p, "{}\n", false).unwrap_err();
        assert!(err.contains("WARDENLENS_BLESS=1"), "{err}");
        assert_eq!(std::fs::read(&p).unwrap(), b"{\xff}\n");
    }

    /// Only the line count differs: the hint names the first extra line, and past the shorter
    /// side's end it says so.
    #[test]
    fn hint_names_the_first_extra_line() {
        let h = diff_hint("a\nb\n", "a\nb\nc\n").unwrap();
        assert!(h.contains("line 3") && h.contains("served:    c"), "{h}");
        let h = diff_hint("a\nb", "a\nb\nc").unwrap();
        assert!(h.contains("line 3") && h.contains("<end of file>"), "{h}");
    }

    /// The committed spec is already in canonical form and has no CR.
    #[test]
    fn committed_spec_is_canonical_and_lf_only() {
        let s = std::fs::read_to_string(snapshot_path()).unwrap();
        let v: Value = serde_json::from_str(&s).unwrap();
        assert_eq!(render(&v), s);
        assert!(!s.contains('\r'));
    }
}
