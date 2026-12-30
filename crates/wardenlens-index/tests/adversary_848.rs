//! Adversarial tests for #848 (migration 9, motion settings per camera): an index of every older
//! version, built from the released scripts, with ordinary and with odd rows. Synthetic data only.
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    reason = "adversary tests: a failed setup step is a test failure"
)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use wardenlens_core::camera::CameraId;
use wardenlens_core::motion::{MotionDetect, MotionSettings, MotionSettingsEdit, Setting as _};
use wardenlens_core::time::UnixMs;
use wardenlens_index::Index;

const T: i64 = 1_700_000_000_000;
const SCRIPTS: [&str; 9] = [
    include_str!("../migrations/000_bootstrap.sql"),
    include_str!("../migrations/001_segments.sql"),
    include_str!("../migrations/002_cameras.sql"),
    include_str!("../migrations/003_api_tokens.sql"),
    include_str!("../migrations/004_camera_basic_auth.sql"),
    include_str!("../migrations/005_events.sql"),
    include_str!("../migrations/006_users_sessions.sql"),
    include_str!("../migrations/007_event_verdicts.sql"),
    include_str!("../migrations/008_motion_masks.sql"),
];

struct Fx {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

/// An index of `version`, as the release of that version leaves it.
fn old_index(version: usize) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("index.db");
    let c = Connection::open(&path).unwrap();
    c.execute_batch(&format!(
        "PRAGMA application_id = {}; PRAGMA journal_mode = WAL;",
        0x574C_4958
    ))
    .unwrap();
    for sql in &SCRIPTS[..=version] {
        c.execute_batch(sql).unwrap();
    }
    drop(c);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    Fx { _dir: dir, path }
}

fn cam(s: &str) -> CameraId {
    CameraId::new(s).unwrap()
}

/// As a tool would that does not check what it writes.
fn raw(path: &Path, sql: &str) {
    let c = Connection::open(path).unwrap();
    c.execute_batch(&format!("PRAGMA ignore_check_constraints = ON; {sql}"))
        .unwrap();
}

fn insert(id: &str, model: &str) -> String {
    format!(
        "INSERT INTO cameras (id, model, rtsp_port, main_path, created_at_ms, updated_at_ms) \
         VALUES ('{id}', '{model}', 554, '/main', {T}, {T});"
    )
}

/// What `list_cameras` gives, as text.
fn listed(idx: &Index) -> Vec<String> {
    let all = idx.list_cameras(&[]).unwrap();
    all.iter().map(|c| c.record().id().to_string()).collect()
}

#[test]
fn an_index_of_every_older_version_opens_with_the_defaults_and_takes_a_change() {
    for version in 0..=8 {
        let f = old_index(version);
        if version >= 2 {
            raw(&f.path, &(insert("a", "acme/c1") + &insert("b", "acme/c1")));
        }
        let mut idx = Index::open(&f.path).unwrap_or_else(|e| panic!("version {version}: {e:?}"));
        if version < 2 {
            assert_eq!(listed(&idx), [""; 0]);
            continue;
        }
        assert_eq!(listed(&idx), ["a", "b"]);
        let edit = MotionSettingsEdit {
            detect: Some(MotionDetect::Off),
            ..Default::default()
        };
        let change = idx.edit_motion_settings(&cam("a"), edit, UnixMs::new(T).unwrap());
        assert_eq!(change.unwrap().unwrap().changed().count(), 1);
        drop(idx);
        let idx = Index::open(&f.path).unwrap();
        let of = |id| idx.motion_settings(&cam(id)).unwrap().unwrap();
        assert_eq!(of("a").settings.detect, MotionDetect::Off);
        assert_eq!(of("b").settings, MotionSettings::default());
        assert_eq!(of("b").unknown, [""; 0]);
    }
}

/// A row that breaks a CHECK of an older migration but that every reader takes: the index opens and
/// all cameras are listed when the row is in an index of this version. It must not stop the update.
#[test]
fn a_row_that_is_read_fine_does_not_stop_the_update() {
    let long = format!("acme/{}", "m".repeat(62));
    let row = insert("odd", &long) + &insert("fine", "acme/c1");

    let now = old_index(8);
    drop(Index::open(&now.path).unwrap());
    raw(&now.path, &row);
    let idx = Index::open(&now.path).unwrap();
    assert_eq!(listed(&idx), ["fine", "odd"]);

    let old = old_index(8);
    raw(&old.path, &row);
    let idx = Index::open(&old.path).unwrap_or_else(|e| panic!("the update fails: {e:?}"));
    assert_eq!(listed(&idx), ["fine", "odd"]);
}

/// "An unknown value costs one setting of one camera": also at the next update, which adds a column
/// to `cameras` like migrations 4, 8 and 9 did. The CHECKs are off here as in the migration runner; a
/// step through the runner itself is in `migrate_tests::a_later_step_takes_an_unknown_setting_too`.
#[test]
fn an_unknown_setting_does_not_stop_the_next_added_column() {
    for (name, _) in MotionSettings::default().named() {
        let f = old_index(8);
        raw(&f.path, &insert("a", "acme/c1"));
        drop(Index::open(&f.path).unwrap());
        raw(&f.path, &format!("UPDATE cameras SET {name} = 'vibe';"));
        let idx = Index::open(&f.path).unwrap();
        assert_eq!(
            idx.motion_settings(&cam("a")).unwrap().unwrap().unknown,
            [name]
        );
        drop(idx);
        let c = Connection::open(&f.path).unwrap();
        let next = "PRAGMA ignore_check_constraints = ON; \
                    ALTER TABLE cameras ADD COLUMN later INTEGER NOT NULL DEFAULT 0";
        assert_eq!(c.execute_batch(next), Ok(()), "{name}");
    }
}

/// A crash leaves the unknown value in the `-wal`; the open judges that by another connection.
#[test]
fn an_unknown_value_in_the_log_of_a_crash_is_taken_too() {
    let f = old_index(8);
    raw(&f.path, &(insert("a", "acme/c1") + &insert("b", "acme/c1")));
    drop(Index::open(&f.path).unwrap());
    let c = Connection::open(&f.path).unwrap();
    c.execute_batch(
        "PRAGMA ignore_check_constraints = ON; BEGIN; UPDATE index_meta SET instance_id = instance_id; \
         UPDATE cameras SET motion_detect = 'vibe' WHERE id = 'a'; COMMIT;",
    )
    .unwrap();
    // The copy of main file and log is what a crash leaves.
    let copy = tempfile::tempdir().unwrap();
    std::fs::set_permissions(copy.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    for name in ["index.db", "index.db-wal"] {
        let to = copy.path().join(name);
        std::fs::copy(f.path.with_file_name(name), &to).unwrap();
        std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    assert!(
        std::fs::metadata(copy.path().join("index.db-wal"))
            .unwrap()
            .len()
            > 0
    );
    drop(c);
    let idx = Index::open(&copy.path().join("index.db")).unwrap();
    assert_eq!(listed(&idx), ["a", "b"]);
    let got = idx.motion_settings(&cam("a")).unwrap().unwrap();
    assert_eq!(got.unknown, [MotionDetect::NAME]);
}
