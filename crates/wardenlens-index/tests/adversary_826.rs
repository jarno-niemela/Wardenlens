//! Adversarial tests for #826 (the motion mask per camera): several processes that edit at once, a
//! walk of saves, edits, removals and restarts against a model, the log cut at every frame, and
//! masks that outlive the view they were learned from. Public API and temp databases only.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::too_many_lines,
    clippy::print_stdout,
    reason = "adversary tests: a failed setup step is a test failure"
)]

use std::collections::BTreeMap;
use std::num::NonZeroU16;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use wardenlens_core::camera::{CameraId, ModelRef, RtspPath, StreamSet};
use wardenlens_core::time::UnixMs;
use wardenlens_index::{AreasRevision, CameraRecord, Index, IndexError, Registration};

const T: i64 = 1_700_000_000_000;
const CHILD: &str = "WARDENLENS_ADV_826_INDEX";

struct Fx {
    dir: tempfile::TempDir,
    path: PathBuf,
}

fn fixture() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("index.db");
    Fx { dir, path }
}

fn cam(s: &str) -> CameraId {
    CameraId::new(s).unwrap()
}

fn ms(n: i64) -> UnixMs {
    UnixMs::new(n).unwrap()
}

fn record(id: &str, main: &str) -> CameraRecord {
    CameraRecord::new(
        cam(id),
        ModelRef::new("acme", "c1").unwrap(),
        NonZeroU16::new(554).unwrap(),
        StreamSet::new(RtspPath::new(main).unwrap(), None),
    )
}

fn registration(idx: &Index, id: &str) -> Registration {
    idx.get_camera(&cam(id), &[])
        .unwrap()
        .unwrap()
        .registration()
}

fn add(idx: &mut Index, id: &str, now: i64) -> Registration {
    idx.insert_camera(&record(id, "/main"), &[], ms(now))
        .unwrap();
    registration(idx, id)
}

type State = (Option<Vec<u8>>, Option<(Vec<u8>, u64)>);

fn state(idx: &Index, id: &str) -> State {
    let Some(stored) = idx.get_camera(&cam(id), &[]).unwrap() else {
        return (None, None);
    };
    let of = stored.registration();
    (
        idx.learned_mask(&of).unwrap(),
        idx.mask_areas(&of)
            .unwrap()
            .map(|a| (a.bytes, a.revision.get())),
    )
}

fn is_retry(e: &IndexError) -> bool {
    e.is_transient()
        || matches!(
            e,
            IndexError::SidecarsChanging | IndexError::OutdatedAreas { .. }
        )
}

/// The body of one editing process; does nothing in a normal run. Prints each revision it was given.
#[test]
fn child_editor() {
    let Some(path) = std::env::var_os(CHILD) else {
        return;
    };
    let mut idx = loop {
        match Index::open(Path::new(&path)) {
            Ok(i) => break i,
            Err(e) if is_retry(&e) => {}
            Err(e) => panic!("{e:?}"),
        }
    };
    let of = registration(&idx, "cam1");
    let mut done = 0;
    while done < 20 {
        let read = idx.mask_areas(&of).unwrap();
        let (mut bytes, rev) = read.map_or((vec![], AreasRevision::default()), |a| {
            (a.bytes, a.revision)
        });
        // Each edit adds one byte to what was read: a lost edit is a missing byte.
        bytes.push(1);
        match idx.save_mask_areas(&of, rev, &bytes) {
            Ok(new) => {
                done += 1;
                println!("REV {}", new.get());
            }
            Err(e) if is_retry(&e) => {}
            Err(e) => panic!("{e:?}"),
        }
        match idx.save_learned_mask(&of, &[done; 9000]) {
            Ok(()) => {}
            Err(e) if is_retry(&e) => {}
            Err(e) => panic!("{e:?}"),
        }
    }
}

#[test]
fn no_edit_of_four_processes_is_lost_and_each_gets_its_own_revision() {
    let f = fixture();
    add(&mut Index::open(&f.path).unwrap(), "cam1", T);
    let mut children: Vec<_> = (0..4)
        .map(|_| {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "child_editor", "--nocapture"])
                .env(CHILD, &f.path)
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let (tx, rx) = std::sync::mpsc::channel();
    for c in &mut children {
        let (mut out, tx) = (c.stdout.take().unwrap(), tx.clone());
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = std::io::Read::read_to_string(&mut out, &mut text);
            let _ = tx.send(text);
        });
    }
    // A hang guard only: one run takes about 1 s on a loaded host.
    let texts: Vec<_> = (0..4)
        .map_while(|_| rx.recv_timeout(std::time::Duration::from_mins(2)).ok())
        .collect();
    if texts.len() < 4 {
        for c in &mut children {
            let _ = c.kill();
        }
    }
    for mut c in children {
        assert!(c.wait().unwrap().success(), "{texts:?}");
    }
    let mut revisions: Vec<u64> = texts
        .iter()
        .flat_map(|t| t.lines())
        .filter_map(|l| l.split_once("REV "))
        .map(|(_, n)| n.parse().unwrap())
        .collect();
    revisions.sort_unstable();
    assert_eq!(revisions, (1..=80).collect::<Vec<_>>());
    let idx = Index::open(&f.path).unwrap();
    assert_eq!(state(&idx, "cam1").1, Some((vec![1; 80], 80)));
    assert_eq!(state(&idx, "cam1").0.unwrap().len(), 9000);
}

/// Saves, edits (also outdated ones and for old registrations), removals, additions and restarts
/// in many orders: the store equals a model after each step.
#[test]
fn a_long_walk_of_saves_edits_removals_and_restarts_equals_a_model() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    // Ids that a prefix or a pattern would mix up.
    let ids = ["cam1", "cam10", "cam-1"];
    let mut live: BTreeMap<&str, (Registration, State)> = BTreeMap::new();
    let mut gone: Vec<Registration> = Vec::new();
    let mut seed = 0x826_u64;
    let mut hits = [0; 8];
    for step in 0..1500_i64 {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let r = (seed >> 33) as usize;
        let id = ids[r % 3];
        let value = vec![(step % 251) as u8; 1 + (r / 7) % 4096];
        match ((r / 3) % 12, live.get_mut(id)) {
            (0..=2, Some((of, s))) => {
                let big = value.repeat(12);
                idx.save_learned_mask(of, &big).unwrap();
                s.0 = Some(big);
                hits[0] += 1;
            }
            (3..=5, Some((of, s))) => {
                let rev = s.1.as_ref().map_or(0, |a| a.1);
                let new = idx
                    .save_mask_areas(of, AreasRevision::new(rev), &value)
                    .unwrap();
                assert_eq!(new.get(), rev + 1);
                s.1 = Some((value, rev + 1));
                hits[1] += 1;
            }
            (6, Some((of, s))) => {
                let rev = s.1.as_ref().map_or(0, |a| a.1);
                for bad in [
                    rev + 1,
                    rev.wrapping_sub(1),
                    rev + (1 << 32),
                    rev | (1 << 63),
                ] {
                    let e = idx
                        .save_mask_areas(of, AreasRevision::new(bad), &value)
                        .unwrap_err();
                    assert!(
                        matches!(e, IndexError::OutdatedAreas { current } if current.get() == rev)
                    );
                }
                hits[2] += 1;
            }
            (7, Some(_)) => {
                assert!(idx.remove_camera(&cam(id)).unwrap());
                gone.push(live.remove(id).unwrap().0);
                hits[3] += 1;
            }
            (8, _) => {
                drop(idx);
                idx = Index::open(&f.path).unwrap();
                hits[4] += 1;
            }
            (9, Some(_)) => {
                idx.upsert_camera(&record(id, "/main"), &[], ms(T + step))
                    .unwrap();
                hits[5] += 1;
            }
            (10, _) if !gone.is_empty() => {
                let old = &gone[r % gone.len()];
                let e = idx.learned_mask(old).unwrap_err();
                assert!(matches!(e, IndexError::CameraNotRegistered), "{e:?}");
                let e = idx.save_learned_mask(old, &value).unwrap_err();
                assert!(matches!(e, IndexError::CameraNotRegistered), "{e:?}");
                let e = idx
                    .save_mask_areas(old, AreasRevision::default(), &value)
                    .unwrap_err();
                assert!(matches!(e, IndexError::CameraNotRegistered), "{e:?}");
                hits[6] += 1;
            }
            (_, None) => {
                live.insert(id, (add(&mut idx, id, T + step), (None, None)));
                hits[7] += 1;
            }
            _ => {}
        }
        for id in ids {
            let want = live.get(id).map_or((None, None), |(_, s)| s.clone());
            assert!(state(&idx, id) == want, "{id} at step {step}");
        }
    }
    assert!(hits.iter().all(|n| *n > 20), "{hits:?}");
}

/// A power cut at any frame of the log leaves a state that was committed, in order, never half a
/// save, and never the old mask with the camera that was added again.
#[test]
fn a_log_cut_at_any_frame_leaves_a_committed_state() {
    let f = fixture();
    add(&mut Index::open(&f.path).unwrap(), "cam1", T);
    let c = Connection::open(&f.path).unwrap();
    c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); BEGIN; SELECT count(*) FROM cameras;")
        .unwrap();
    let mut idx = Index::open(&f.path).unwrap();
    let of = registration(&idx, "cam1");
    let seen = |idx: &Index| {
        let at = idx
            .get_camera(&cam("cam1"), &[])
            .unwrap()
            .map(|s| s.registration());
        (at, state(idx, "cam1"))
    };
    let mut states = vec![seen(&idx)];
    idx.save_learned_mask(&of, &vec![1; 38_416]).unwrap();
    states.push(seen(&idx));
    let rev = idx
        .save_mask_areas(&of, AreasRevision::default(), &[2; 4096])
        .unwrap();
    states.push(seen(&idx));
    idx.save_learned_mask(&of, &vec![3; 49_152]).unwrap();
    states.push(seen(&idx));
    idx.save_mask_areas(&of, rev, &[4; 10]).unwrap();
    states.push(seen(&idx));
    idx.remove_camera(&cam("cam1")).unwrap();
    states.push(seen(&idx));
    add(&mut idx, "cam1", T + 1);
    states.push(seen(&idx));
    let wal = std::fs::read(f.dir.path().join("index.db-wal")).unwrap();
    let frame = 24 + u32::from_be_bytes(wal[8..12].try_into().unwrap()) as usize;
    let mut last = 0;
    let mut reached = vec![false; states.len()];
    for n in 0..=(wal.len() - 32) / frame {
        for cut in [32 + n * frame, 32 + n * frame + frame / 2] {
            if cut > wal.len() {
                continue;
            }
            let g = fixture();
            for (name, bytes) in [
                ("index.db", std::fs::read(&f.path).unwrap()),
                ("index.db-wal", wal[..cut].to_vec()),
            ] {
                let p = g.dir.path().join(name);
                std::fs::write(&p, bytes).unwrap();
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
            }
            let idx = Index::open(&g.path).unwrap();
            let got = seen(&idx);
            let i = states
                .iter()
                .position(|s| *s == got)
                .unwrap_or_else(|| panic!("no committed state at {cut}"));
            assert!(i >= last, "cut {cut}: {i} after {last}");
            last = i;
            reached[i] = true;
        }
    }
    assert!(reached.iter().all(|r| *r), "{reached:?}");
}

/// The row of a camera was deleted by a tool that does not enforce foreign keys (SQLite's default),
/// so its mask stayed. A camera added later under the id must not get it.
#[test]
fn a_camera_added_again_never_gets_a_mask_that_was_left_behind() {
    let f = fixture();
    {
        let mut idx = Index::open(&f.path).unwrap();
        let of = add(&mut idx, "cam1", T);
        idx.save_learned_mask(&of, b"old view").unwrap();
        idx.save_mask_areas(&of, AreasRevision::default(), b"old areas")
            .unwrap();
    }
    Connection::open(&f.path)
        .unwrap()
        .execute_batch("PRAGMA foreign_keys = OFF; DELETE FROM cameras WHERE id = 'cam1';")
        .unwrap();
    let mut idx = Index::open(&f.path).unwrap();
    add(&mut idx, "cam1", T + 1);
    assert_eq!(state(&idx, "cam1"), (None, None));
}

/// ADR 0017 section 4: damaged or oversized bytes are logged once and learned again. That needs an
/// index that still opens.
#[test]
fn an_index_with_a_damaged_mask_value_still_opens() {
    let mut refused = Vec::new();
    for damage in [
        "learned = zeroblob(49153)",
        "learned = zeroblob(0)",
        "areas = zeroblob(4097)",
        "areas_revision = -1",
    ] {
        let f = fixture();
        {
            let mut idx = Index::open(&f.path).unwrap();
            let of = add(&mut idx, "cam1", T);
            idx.save_learned_mask(&of, b"learned").unwrap();
            idx.save_mask_areas(&of, AreasRevision::default(), b"areas")
                .unwrap();
        }
        Connection::open(&f.path)
            .unwrap()
            .execute_batch(&format!(
                "PRAGMA ignore_check_constraints = ON; UPDATE motion_masks SET {damage};"
            ))
            .unwrap();
        let column = damage.split_once(' ').unwrap().0;
        match Index::open(&f.path) {
            Err(e) => refused.push(format!("{damage}: {e:?}")),
            Ok(mut idx) => {
                let of = registration(&idx, "cam1");
                let e = if column == "learned" {
                    idx.learned_mask(&of).unwrap_err()
                } else {
                    idx.mask_areas(&of).unwrap_err()
                };
                assert!(
                    matches!(e, IndexError::CorruptMaskRow { field } if field == column),
                    "{damage}: {e:?}"
                );
                idx.save_learned_mask(&of, b"again").unwrap();
                assert_eq!(idx.learned_mask(&of).unwrap().unwrap(), b"again");
            }
        }
    }
    assert!(refused.is_empty(), "{refused:#?}");
}

/// The path of a camera is changed to another view (another channel of a recorder), as `import` does
/// with `upsert_camera`: what was learned from the old view must not filter the new one.
#[test]
fn what_was_learned_is_not_used_after_the_stream_of_the_camera_changed() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let of = add(&mut idx, "cam1", T);
    idx.save_learned_mask(&of, b"old view").unwrap();
    idx.upsert_camera(&record("cam1", "/channel2"), &[], ms(T + 1))
        .unwrap();
    assert_eq!(state(&idx, "cam1"), (None, None));
    let e = idx.save_learned_mask(&of, b"old view").unwrap_err();
    assert!(matches!(e, IndexError::CameraNotRegistered), "{e:?}");
}
