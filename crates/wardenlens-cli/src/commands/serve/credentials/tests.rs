use std::sync::atomic::Ordering;

use secrecy::{ExposeSecret, SecretString};
use wardenlens_core::camera::CredentialSource;
use wardenlens_vault::Scan;

use super::super::tests::Site;
use super::*;
use crate::test_support::guarded;
use crate::test_support::held_lookup::held;

fn cam() -> CameraId {
    CameraId::new("cam-a").unwrap()
}

fn login(site: &Site, user: &str, password: &str) {
    site.add_model(
        "cam-a",
        ("reolink", "rlc-520a"),
        true,
        true,
        Some((user, password)),
        None,
    );
}

fn read(source: &VaultFile) -> Result<Option<(String, String)>, VaultReadError> {
    let found = source.lookup(&cam())?;
    Ok(found.map(|c| (c.user, c.password.expose_secret().to_owned())))
}

/// Every call reads the vault: a login that was changed, or removed, is seen by the next one.
#[test]
fn a_changed_login_is_seen_by_the_next_read() {
    let site = Site::new();
    login(&site, "u1", "p1");
    let source = VaultFile::new(&site.config);
    let pair = |u: &str, p: &str| Ok(Some((u.to_owned(), p.to_owned())));
    assert_eq!(read(&source), pair("u1", "p1"));
    login(&site, "u1", "p2");
    assert_eq!(read(&source), pair("u1", "p2"));
    let mut vault = Vault::open(
        &vault_path(&site.config),
        KeyFile::load(site.config.key_file()).unwrap(),
    )
    .unwrap();
    vault
        .rm(&cam().entry_id(EntryKind::Credential).unwrap())
        .unwrap();
    // The source holds no lock and no handle: another opener wrote in between.
    assert_eq!(read(&source), Ok(None));
}

/// Several tasks ask at once while the first read is blocked. On a runtime with one thread this
/// test goes on only if the blocked read does not hold that thread. The reads then run one after
/// the other, never two at a time.
#[test]
fn several_tasks_can_read_at_once() {
    guarded(true, || async {
        let site = Site::new();
        login(&site, "u1", "p1");
        let (lookup, mut holder) = held(VaultFile::new(&site.config));
        let source = OneAtATime::new(lookup);
        let tasks: Vec<_> = (0..8)
            .map(|_| {
                let source = source.clone();
                tokio::spawn(async move { source.credential(&cam()).await.map(|c| c.is_some()) })
            })
            .collect();
        holder.begun.recv().await.unwrap();
        assert!(tasks.iter().all(|t| !t.is_finished()));
        for _ in 0..8 {
            holder.release.send(()).unwrap();
        }
        for task in tasks {
            assert_eq!(task.await.unwrap(), Ok(true));
        }
        assert_eq!(holder.most.load(Ordering::SeqCst), 1);
    });
}

/// Each step that can fail has its own error, and none holds a value or a path.
#[test]
fn each_failure_is_named() {
    let site = Site::new();
    login(&site, "u1", "p1");
    let source = VaultFile::new(&site.config);
    let mut vault = Vault::open(
        &vault_path(&site.config),
        KeyFile::load(site.config.key_file()).unwrap(),
    )
    .unwrap();
    // A text under the credential's id: the kind is not the one the id asks for.
    let id = cam().entry_id(EntryKind::Credential).unwrap();
    vault
        .set(
            &id,
            EntryKind::Secret,
            &Value::Text(SecretString::from("synthetic-value-1".to_owned())),
            Scan::Normal,
        )
        .unwrap();
    drop(vault);
    let shape = read(&source).unwrap_err();
    assert_eq!(shape, VaultReadError::Entry("entry has the wrong shape"));
    std::fs::remove_file(vault_path(&site.config)).unwrap();
    let gone = read(&source).unwrap_err();
    assert_eq!(gone, VaultReadError::Vault);
    std::fs::remove_file(site.config.key_file()).unwrap();
    let key = read(&source).unwrap_err();
    assert_eq!(key, VaultReadError::Key);
    for (e, text) in [
        (shape, "wrong shape"),
        (gone, "the vault cannot be opened"),
        (key, "the key file cannot be used"),
    ] {
        let shown = e.to_string();
        assert!(shown.contains(text), "{shown}");
        assert!(!shown.contains('/') && !shown.contains("synthetic"));
    }
}
