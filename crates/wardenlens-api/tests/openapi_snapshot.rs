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

use wardenlens_api::router;
use wardenlens_api::token::Token;
use wardenlens_core::camera::{
    Camera, CameraDirectory, CameraId, CameraStatus, DirectoryError, LinkStatus,
};
use wardenlens_core::storage::{StorageSnapshot, StorageStatus, StorageStatusError};
use wardenlens_core::token_store::{TokenId, TokenRecord, TokenStore, TokenStoreError};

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
            .map_err(|_| TokenStoreError);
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

fn app() -> (Router, String) {
    let store = Store::default();
    let token = Token::generate().unwrap();
    store.0.lock().unwrap().insert(
        token.id().to_string(),
        TokenRecord {
            digest: token.secret().digest(),
            revoked: false,
        },
    );
    (
        router(
            Arc::new(store),
            NoDir,
            NoStatus,
            NoStorage,
            common::NoLister,
            wardenlens_core::storage::MemorySegmentFiles::new(),
        ),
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
/// map implementation `serde_json` was compiled with.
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

/// `None` when equal; otherwise a short hint naming the first differing line and the bless
/// command. It never contains the whole document.
fn diff_hint(committed: &str, actual: &str) -> Option<String> {
    if committed == actual {
        return None;
    }
    let c: Vec<&str> = committed.split('\n').collect();
    let a: Vec<&str> = actual.split('\n').collect();
    let show = |l: Option<&&str>| {
        l.map_or_else(
            || "<end of file>".to_owned(),
            |l| l.chars().take(120).collect::<String>(),
        )
    };
    (0..c.len().max(a.len())).find_map(|i| {
        let (cl, al) = (c.get(i), a.get(i));
        (cl != al).then(|| {
            format!(
                "docs/openapi.json differs from the served spec at line {}:\n  committed: {}\n  served:    {}\n\
                 If the change is intended, run `WARDENLENS_BLESS=1 cargo test -p wardenlens-api --test openapi_snapshot` and commit docs/openapi.json.",
                i.saturating_add(1),
                show(cl),
                show(al)
            )
        })
    })
}

/// Temp file in the same directory, then rename.
fn write_atomic(path: &Path, content: &str) {
    let dir = path.parent().unwrap();
    let tmp = dir.join(format!(".openapi.json.tmp.{}", std::process::id()));
    std::fs::write(&tmp, content).unwrap();
    std::fs::rename(&tmp, path).unwrap();
}

fn bless_requested(var: Option<&std::ffi::OsStr>) -> bool {
    var == Some(std::ffi::OsStr::new("1"))
}

#[tokio::test]
async fn committed_spec_matches_served_spec_byte_for_byte() {
    let actual = render(&served_spec().await);
    let path = snapshot_path();
    if bless_requested(std::env::var_os("WARDENLENS_BLESS").as_deref()) {
        write_atomic(&path, &actual);
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!("cannot read docs/openapi.json ({e}); run with WARDENLENS_BLESS=1")
    });
    if let Some(hint) = diff_hint(&committed, &actual) {
        panic!("{hint}");
    }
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
