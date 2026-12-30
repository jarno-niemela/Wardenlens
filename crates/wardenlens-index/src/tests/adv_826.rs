//! Adversarial tests for #826: an index of every older version with data in all its tables, and a
//! store that runs full in the middle of a save.

use rusqlite::types::Value;

use super::camera_tests::{at, catalogue, simple};
use super::*;
use crate::AreasRevision;
use crate::error::IndexError;
use crate::migrate::MIGRATIONS;

/// One row per table that a version adds, by version.
const DATA: [(usize, &str); 7] = [
    (
        1,
        "INSERT INTO segments (camera_id, started_at_ms, duration_ms, ended_at_ms, bytes, frame_count, tier) \
         VALUES ('cam1', 1700000000000, 1000, 1700000001000, 5, 1, 0), ('gone', 1700000000000, 1000, 1700000001000, 5, 1, 1)",
    ),
    (
        2,
        "INSERT INTO cameras (id, model, rtsp_port, main_path, sub_path, created_at_ms, updated_at_ms) \
         VALUES ('cam1', 'acme/c1', 554, '/main', '/sub', 1700000000000, 1700000000000), \
                ('cam2', 'acme/c1', 554, '/main', NULL, 1700000000001, 1700000000001)",
    ),
    (
        3,
        "INSERT INTO api_tokens (id, digest, name, created_at_ms) VALUES ('abcdefgh', zeroblob(32), 'n', 1)",
    ),
    (
        4,
        "UPDATE cameras SET allow_basic_auth = 1 WHERE id = 'cam2'",
    ),
    (
        5,
        "INSERT INTO events (camera_id, kind, sources, started_at_ms, ended_at_ms, end_reason, updated_at_ms) \
         VALUES ('cam1', 1, 1, 1700000000000, 1700000000005, 1, 1700000000005), ('gone', 1, 1, 1700000000000, NULL, NULL, 1700000000000)",
    ),
    (
        6,
        "INSERT INTO users (id, name, role, password_hash, created_at_ms, password_changed_at_ms) VALUES (1, 'u', 1, 'h', 1, 1); \
         INSERT INTO sessions VALUES (zeroblob(32), 1, 1, 1, 2); INSERT INTO auth_keys VALUES (1, zeroblob(32))",
    ),
    (
        7,
        "UPDATE events SET verdict = 3, filter_reason = 1 WHERE camera_id = 'cam1'",
    ),
];

/// Every row of the named tables, with the columns they had in the old version.
fn dump(c: &rusqlite::Connection, tables: &[(String, String)]) -> Vec<(String, Vec<Value>)> {
    let mut out = Vec::new();
    for (table, cols) in tables {
        let mut s = c
            .prepare(&format!("SELECT {cols} FROM {table} ORDER BY 1"))
            .unwrap();
        let n = s.column_count();
        let rows = s
            .query_map([], |r| (0..n).map(|i| r.get(i)).collect())
            .unwrap();
        out.extend(rows.map(|r| (table.clone(), r.unwrap())));
    }
    out
}

fn tables(c: &rusqlite::Connection) -> Vec<(String, String)> {
    let mut s = c
        .prepare(
            "SELECT m.name, group_concat(p.name, ', ') FROM sqlite_master m, pragma_table_info(m.name) p \
             WHERE m.type = 'table' AND m.name NOT IN ('index_meta') GROUP BY m.name ORDER BY m.name",
        )
        .unwrap();
    s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn an_index_of_every_older_version_with_data_migrates_without_a_change_to_a_row() {
    for version in 1..=7 {
        let f = fixture();
        drop(Index::open_with(&f.path, &MIGRATIONS[..version], || {}).unwrap());
        let (old, want) = {
            let c = raw(&f.path);
            for (from, sql) in DATA {
                if from <= version {
                    c.execute_batch(sql).unwrap();
                }
            }
            let t = tables(&c);
            (t.clone(), dump(&c, &t))
        };
        assert!(want.len() > version);
        for _ in 0..2 {
            let mut idx = Index::open(&f.path).unwrap();
            assert_eq!(dump(&idx.conn, &old), want, "from {version}");
            if version >= 2 {
                let stored = idx.list_cameras(&catalogue()).unwrap();
                assert_eq!(stored.len(), 2);
                for s in &stored {
                    idx.save_learned_mask(&s.registration(), &vec![7; 48 * 1024])
                        .unwrap();
                }
            }
        }
    }
}

/// The disk is full: a save says so, and both stored values, the camera and the next save survive.
#[test]
fn a_full_store_refuses_a_save_and_keeps_both_values() {
    let (f, mut idx) = open_new();
    for id in ["cam1", "cam2"] {
        idx.insert_camera(&simple(id), &catalogue(), at(BASE))
            .unwrap();
    }
    let of = |idx: &Index, id: &str| {
        idx.get_camera(&cam(id), &catalogue())
            .unwrap()
            .unwrap()
            .registration()
    };
    let (one, two) = (of(&idx, "cam1"), of(&idx, "cam2"));
    idx.save_learned_mask(&one, b"small").unwrap();
    let rev = idx
        .save_mask_areas(&one, AreasRevision::default(), b"areas")
        .unwrap();
    let pages: i64 = idx
        .conn
        .query_row("PRAGMA page_count", [], |r| r.get(0))
        .unwrap();
    let mut full = 0;
    for spare in 0..14 {
        let _: i64 = idx
            .conn
            .query_row(
                &format!("PRAGMA max_page_count = {}", pages + spare),
                [],
                |r| r.get(0),
            )
            .unwrap();
        for of in [&one, &two] {
            let had = idx.learned_mask(&one).unwrap();
            match idx.save_learned_mask(of, &vec![9; 48 * 1024]) {
                Ok(()) => {}
                Err(e) => {
                    full += 1;
                    assert!(
                        matches!(
                            e,
                            IndexError::Sqlite {
                                code: Some(rusqlite::ErrorCode::DiskFull),
                                ..
                            }
                        ),
                        "{e:?}"
                    );
                    assert_eq!(idx.learned_mask(&one).unwrap(), had);
                }
            }
            let areas = idx.mask_areas(&one).unwrap().unwrap();
            assert_eq!(
                (areas.bytes.as_slice(), areas.revision),
                (&b"areas"[..], rev)
            );
        }
    }
    assert!(full > 10, "{full}");
    // Removing needs no new page and works on a full store.
    assert!(idx.remove_camera(&cam("cam1")).unwrap());
    idx.save_learned_mask(&two, &vec![8; 48 * 1024]).unwrap();
    drop(idx);
    let idx = Index::open(&f.path).unwrap();
    assert!(matches!(
        idx.learned_mask(&one),
        Err(IndexError::CameraNotRegistered)
    ));
    assert_eq!(idx.learned_mask(&two).unwrap().unwrap(), vec![8; 48 * 1024]);
}
