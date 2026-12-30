//! The motion settings of a camera (#848): defaults, round trips, the CHECKs, one unknown value,
//! and what keeps or drops them.

use rusqlite::types::Value;
use wardenlens_core::motion::{
    MotionDetect, MotionDevice, MotionMethod, MotionSettings, MotionSettingsEdit, Sensitivity,
    Setting,
};

use super::camera_tests::{at, catalogue, generation, record, simple};
use super::*;
use crate::migrate::MIGRATIONS;
use crate::motion::{ChangedSetting, StoredMotionSettings};

const ALL_SET: MotionSettings = MotionSettings {
    detect: MotionDetect::Off,
    method: MotionMethod::Census,
    sensitivity: Sensitivity::High,
    device: MotionDevice::Gpu,
};

fn every(s: MotionSettings) -> MotionSettingsEdit {
    MotionSettingsEdit {
        detect: Some(s.detect),
        method: Some(s.method),
        sensitivity: Some(s.sensitivity),
        device: Some(s.device),
    }
}

fn with_cameras(ids: &[&str]) -> (Fixture, Index) {
    let (f, mut idx) = open_new();
    for id in ids {
        idx.insert_camera(&simple(id), &catalogue(), at(BASE))
            .unwrap();
    }
    (f, idx)
}

fn set(idx: &mut Index, id: &str, edit: MotionSettingsEdit) -> Vec<ChangedSetting> {
    let change = idx.edit_motion_settings(&cam(id), edit, at(BASE + 1));
    change.unwrap().unwrap().changed().collect()
}

fn known(settings: MotionSettings) -> StoredMotionSettings {
    StoredMotionSettings {
        settings,
        unknown: Vec::new(),
    }
}

fn get(idx: &Index, id: &str) -> StoredMotionSettings {
    idx.motion_settings(&cam(id)).unwrap().unwrap()
}

fn row(idx: &Index, id: &str) -> Vec<Value> {
    idx.conn
        .query_row("SELECT * FROM cameras WHERE id = ?1", [id], |r| {
            (0..13).map(|i| r.get(i)).collect()
        })
        .unwrap()
}

/// As a tool would that does not check what it writes.
fn force(idx: &Index, id: &str, column: &str, literal: &str) {
    idx.conn
        .execute_batch(&format!(
            "PRAGMA ignore_check_constraints = ON; \
             UPDATE cameras SET {column} = {literal} WHERE id = '{id}'; \
             PRAGMA ignore_check_constraints = OFF;"
        ))
        .unwrap();
}

#[test]
fn a_new_camera_and_one_from_before_the_migration_have_the_defaults() {
    let (_f, idx) = with_cameras(&["new"]);
    assert_eq!(get(&idx, "new"), known(MotionSettings::default()));

    let f = fixture();
    drop(Index::open_with(&f.path, &MIGRATIONS[..8], || {}).unwrap());
    raw(&f.path)
        .execute_batch(
            "INSERT INTO cameras (id, model, rtsp_port, main_path, created_at_ms, updated_at_ms, registration) \
             VALUES ('old', 'acme/c1', 554, '/main', 1700000000000, 1700000000000, 5); \
             INSERT INTO motion_masks (camera_id, learned) VALUES ('old', x'01')",
        )
        .unwrap();
    let idx = Index::open(&f.path).unwrap();
    assert_eq!(get(&idx, "old"), known(MotionSettings::default()));
    let stored = idx.list_cameras(&catalogue()).unwrap().remove(0);
    let mask = idx.learned_mask(&stored.registration()).unwrap();
    assert_eq!(mask, Some(vec![1]), "the mask is still that of the camera");
}

#[test]
fn every_value_is_written_and_read_back_by_the_next_open() {
    let (f, mut idx) = with_cameras(&["cam1", "cam2"]);
    let mut all = vec![ALL_SET];
    all.extend(
        MotionDetect::ALL
            .iter()
            .map(|&detect| MotionSettings { detect, ..ALL_SET }),
    );
    all.extend(
        MotionMethod::ALL
            .iter()
            .map(|&method| MotionSettings { method, ..ALL_SET }),
    );
    all.extend(Sensitivity::ALL.iter().map(|&sensitivity| MotionSettings {
        sensitivity,
        ..ALL_SET
    }));
    all.extend(
        MotionDevice::ALL
            .iter()
            .map(|&device| MotionSettings { device, ..ALL_SET }),
    );
    for want in all {
        let change = idx
            .edit_motion_settings(&cam("cam1"), every(want), at(BASE + 1))
            .unwrap()
            .unwrap();
        assert_eq!(change.new, want);
        assert_eq!(get(&idx, "cam1"), known(want));
    }
    let last = get(&idx, "cam1");
    assert_ne!(last.settings, MotionSettings::default());
    drop(idx);
    let idx = Index::open(&f.path).unwrap();
    assert_eq!(get(&idx, "cam1"), last);
    assert_eq!(get(&idx, "cam2"), known(MotionSettings::default()));
}

/// The list of the schema is that of core, with core's default.
#[test]
fn the_checks_list_exactly_the_values_of_core() {
    fn column<T: Setting + Default>() -> String {
        let quoted: Vec<String> = T::ALL.iter().map(|v| format!("'{}'", v.as_str())).collect();
        format!(
            "ADD COLUMN {name} TEXT NOT NULL DEFAULT '{default}'\n  CHECK ({name} IN ({all}));",
            name = T::NAME,
            default = T::default().as_str(),
            all = quoted.join(", ")
        )
    }
    let sql = MIGRATIONS[8].sql;
    for want in [
        column::<MotionDetect>(),
        column::<MotionMethod>(),
        column::<Sensitivity>(),
        column::<MotionDevice>(),
    ] {
        assert!(sql.contains(&want), "{want}");
    }
    assert_eq!(sql.matches("ADD COLUMN").count(), 4);

    let (_f, idx) = with_cameras(&["cam1"]);
    for (name, _) in MotionSettings::default().named() {
        for bad in ["'AUTO'", "''", "'vibe'", "NULL", "1", "x'00'"] {
            let write = format!("UPDATE cameras SET {name} = {bad}");
            assert!(idx.conn.execute(&write, []).is_err(), "{write}");
        }
    }
}

#[test]
fn an_edit_returns_old_and_new_and_changes_only_what_it_names() {
    let (_f, mut idx) = with_cameras(&["cam1", "cam2"]);
    let (one, two) = (row(&idx, "cam1"), row(&idx, "cam2"));
    let of = idx.get_camera(&cam("cam1"), &catalogue()).unwrap().unwrap();
    idx.save_learned_mask(&of.registration(), b"learned")
        .unwrap();
    let before = generation(&idx);

    let edit = MotionSettingsEdit {
        method: Some(MotionMethod::Flow),
        device: Some(MotionDevice::Auto),
        ..Default::default()
    };
    let changed = set(&mut idx, "cam1", edit);
    let want = ChangedSetting {
        name: "motion_method",
        old: "average",
        new: "flow",
    };
    assert_eq!(changed, [want]);
    assert_eq!(generation(&idx), before + 1);
    let mut expected = one;
    expected[6] = Value::Integer(BASE + 1); // updated_at_ms
    expected[10] = Value::Text("flow".to_owned());
    assert_eq!(row(&idx, "cam1"), expected);
    assert_eq!(row(&idx, "cam2"), two);
    let mask = idx.learned_mask(&of.registration()).unwrap();
    assert_eq!(mask.as_deref(), Some(&b"learned"[..]));

    let names: Vec<_> = set(&mut idx, "cam1", every(ALL_SET))
        .iter()
        .map(|c| (c.name, c.old, c.new))
        .collect();
    let want = [
        ("motion_detect", "auto", "off"),
        ("motion_method", "flow", "census"),
        ("motion_sensitivity", "medium", "high"),
        ("motion_device", "auto", "gpu"),
    ];
    assert_eq!(names, want);
}

#[test]
fn an_edit_without_a_difference_or_a_camera_writes_nothing() {
    let (_f, mut idx) = with_cameras(&["cam1"]);
    set(&mut idx, "cam1", every(ALL_SET));
    let (before, stored) = (generation(&idx), row(&idx, "cam1"));
    for edit in [every(ALL_SET), MotionSettingsEdit::default()] {
        let change = idx
            .edit_motion_settings(&cam("cam1"), edit, at(BASE + 9))
            .unwrap()
            .unwrap();
        assert_eq!(change.changed().count(), 0);
        assert_eq!((change.old, change.new), (known(ALL_SET), ALL_SET));
    }
    let missing = idx.edit_motion_settings(&cam("nobody"), every(ALL_SET), at(BASE + 9));
    assert_eq!(missing.unwrap(), None);
    assert_eq!(idx.motion_settings(&cam("nobody")).unwrap(), None);
    assert_eq!(generation(&idx), before);
    assert_eq!(row(&idx, "cam1"), stored);
}

/// One bad value costs one setting of one camera, and the next edit repairs it.
#[test]
fn an_unknown_value_gives_the_default_of_that_setting_and_leaves_all_else_alone() {
    for (i, (name, default)) in MotionSettings::default().named().into_iter().enumerate() {
        for bad in ["'vibe'", "''", "'AVERAGE'", "CAST(x'ff' AS TEXT)"] {
            let (_f, mut idx) = with_cameras(&["cam1", "cam2"]);
            for id in ["cam1", "cam2"] {
                set(&mut idx, id, every(ALL_SET));
            }
            force(&idx, "cam1", name, bad);

            let got = get(&idx, "cam1");
            assert_eq!(got.unknown, [name], "{bad}");
            let mut want = ALL_SET.named();
            want[i].1 = default;
            assert_eq!(got.settings.named(), want, "{name} {bad}");
            assert_eq!(get(&idx, "cam2"), known(ALL_SET));
            assert_eq!(idx.list_cameras(&catalogue()).unwrap().len(), 2);
            idx.get_camera(&cam("cam1"), &catalogue()).unwrap().unwrap();

            // Set to the value that is used anyway: still a change of what is stored.
            let changed = set(&mut idx, "cam1", every(got.settings));
            let want = ChangedSetting {
                name,
                old: "unknown",
                new: default,
            };
            assert_eq!(changed, [want], "{bad}");
            assert_eq!(get(&idx, "cam1"), known(got.settings));
        }
    }
}

/// The check at the open reads the file without its CHECKs, so it does not refuse the whole index for
/// one setting: the other cameras are recorded after a restart too.
#[test]
fn the_next_open_takes_an_index_with_an_unknown_value() {
    let (f, mut idx) = with_cameras(&["cam1", "cam2"]);
    set(&mut idx, "cam2", every(ALL_SET));
    force(&idx, "cam1", "motion_method", "'vibe'");
    drop(idx);
    let idx = Index::open(&f.path).unwrap();
    assert_eq!(get(&idx, "cam1").unknown, ["motion_method"]);
    assert_eq!(get(&idx, "cam2"), known(ALL_SET));
    assert_eq!(idx.list_cameras(&catalogue()).unwrap().len(), 2);
}

#[test]
fn registering_again_keeps_the_settings_and_removing_drops_them() {
    let (_f, mut idx) = with_cameras(&["cam1"]);
    set(&mut idx, "cam1", every(ALL_SET));
    let other = record("cam1", ("acme", "c2"), 8554, "/plain", None);
    for again in [simple("cam1"), other] {
        idx.upsert_camera(&again, &catalogue(), at(BASE + 2))
            .unwrap();
        assert_eq!(get(&idx, "cam1"), known(ALL_SET));
    }
    idx.forget_view(&cam("cam1")).unwrap();
    idx.set_camera_basic_auth(&cam("cam1"), true, at(BASE + 3))
        .unwrap();
    assert_eq!(get(&idx, "cam1"), known(ALL_SET));

    assert!(idx.remove_camera(&cam("cam1")).unwrap());
    assert_eq!(idx.motion_settings(&cam("cam1")).unwrap(), None);
    idx.insert_camera(&simple("cam1"), &catalogue(), at(BASE + 4))
        .unwrap();
    assert_eq!(get(&idx, "cam1"), known(MotionSettings::default()));
}
