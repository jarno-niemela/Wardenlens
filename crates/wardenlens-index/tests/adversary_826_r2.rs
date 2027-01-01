//! Adversarial tests for #826 round 2 (a mask belongs to one view): a second process that learns
//! while the camera changes its view under the same id, and the log cut at every frame of the change
//! and of the migration. Public API and temp databases only.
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

use std::num::NonZeroU16;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use rusqlite::Connection;
use wardenlens_core::camera::{CameraId, ModelRef, RtspPath, StreamSet};
use wardenlens_core::time::UnixMs;
use wardenlens_index::{AreasRevision, CameraRecord, Index, IndexError, Registration};

const T: i64 = 1_700_000_000_000;
const CHILD: &str = "WARDENLENS_ADV_826_R2_INDEX";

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

const VIEWS: [&str; 3] = ["/main", "/channel2", "/channel3"];
const END: &str = "/end";

/// A service: it takes the camera from the listing, and saves what this view taught it (the path)
/// until it is told that the view is gone. What it reads for a view was always learned from it.
#[test]
fn child_service() {
    let Some(path) = std::env::var_os(CHILD) else {
        return;
    };
    let mut idx = Index::open(&PathBuf::from(path)).unwrap();
    println!("READY");
    let (mut saved, mut refused, mut read) = (0, 0, 0);
    loop {
        let cameras = match idx.list_cameras(&[]) {
            Ok(c) => c,
            Err(e) if is_retry(&e) => continue,
            Err(e) => panic!("{e:?}"),
        };
        let Some(stored) = cameras.first() else {
            continue;
        };
        let view = stored.record().streams().main.as_str().to_owned();
        let of = stored.registration();
        loop {
            match idx.learned_mask(&of) {
                Ok(Some(bytes)) => {
                    assert_eq!(bytes, view.as_bytes(), "the mask of another view");
                    read += 1;
                }
                Ok(None) => {}
                Err(IndexError::CameraNotRegistered) => break,
                Err(e) if is_retry(&e) => {}
                Err(e) => panic!("{e:?}"),
            }
            if view == END {
                println!("COUNTS {saved} {refused} {read}");
                return;
            }
            match idx.save_learned_mask(&of, view.as_bytes()) {
                Ok(()) => {
                    saved += 1;
                    if saved == 1 {
                        println!("SAVED");
                    }
                }
                Err(IndexError::CameraNotRegistered) => {
                    refused += 1;
                    break;
                }
                Err(e) if is_retry(&e) => {}
                Err(e) => panic!("{e:?}"),
            }
        }
    }
}

/// The other process. It ends with its test, also when that fails.
struct Service(std::process::Child);

impl Service {
    /// Its output is over, so it ends.
    fn ended(&mut self, before: &str) -> ! {
        panic!(
            "the service ended before {before}: {}",
            self.0.wait().unwrap()
        );
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn a_running_service_never_gives_the_mask_of_one_view_to_another() {
    use std::io::BufRead as _;
    use std::sync::mpsc::{RecvTimeoutError, TryRecvError};
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    add(&mut idx, "cam1", T);
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_service", "--nocapture"])
        .env(CHILD, &f.path)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut service = Service(child);
    let out = std::io::BufReader::new(service.0.stdout.take().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in out.lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    // A hang guard only.
    let guard = std::time::Duration::from_mins(2);
    let wait = |service: &mut Service, what: &str| loop {
        match rx.recv_timeout(guard) {
            Ok(line) if line.contains(what) => return line,
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => panic!("no {what} in {guard:?}"),
            Err(RecvTimeoutError::Disconnected) => service.ended(what),
        }
    };
    wait(&mut service, "READY");
    let retry = |idx: &mut Index, f: &dyn Fn(&mut Index) -> Result<(), IndexError>| loop {
        match f(idx) {
            Ok(()) => return,
            Err(e) if is_retry(&e) => {}
            Err(e) => panic!("{e:?}"),
        }
    };
    let mut previous = registration(&idx, "cam1");
    let mut masks = 0_u32;
    // The rounds alone give the service no turn on a busy host (#908): they go on until it has saved.
    let begin = std::time::Instant::now();
    let mut has_saved = false;
    for n in 1_usize.. {
        loop {
            match rx.try_recv() {
                Ok(line) => has_saved |= line.contains("SAVED"),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => service.ended("its view was gone"),
            }
        }
        if n > 300 && has_saved {
            break;
        }
        assert!(
            has_saved || begin.elapsed() < guard,
            "the service saved nothing in {n} rounds"
        );
        let view = VIEWS[n % 3];
        // Every way to another view: a path, the caller's word, and remove and add.
        match n % 4 {
            0 => {
                retry(&mut idx, &|i| i.remove_camera(&cam("cam1")).map(drop));
                retry(&mut idx, &|i| {
                    i.insert_camera(&record("cam1", view), &[], ms(T))
                });
            }
            1 => {
                retry(&mut idx, &|i| i.forget_view(&cam("cam1")).map(drop));
                retry(&mut idx, &|i| {
                    i.upsert_camera(&record("cam1", view), &[], ms(T)).map(drop)
                });
            }
            _ => retry(&mut idx, &|i| {
                i.upsert_camera(&record("cam1", view), &[], ms(T)).map(drop)
            }),
        }
        let of = registration(&idx, "cam1");
        assert_ne!(of, previous);
        assert!(matches!(
            idx.learned_mask(&previous),
            Err(IndexError::CameraNotRegistered)
        ));
        // Look often enough that the service gets its turn in some rounds.
        for _ in 0..20 {
            if let Some(bytes) = idx.learned_mask(&of).unwrap() {
                assert_eq!(bytes, view.as_bytes(), "round {n}");
                masks += 1;
            }
        }
        previous = of;
    }
    retry(&mut idx, &|i| {
        i.upsert_camera(&record("cam1", END), &[], ms(T)).map(drop)
    });
    let counts = wait(&mut service, "COUNTS");
    assert!(service.0.wait().unwrap().success());
    let n: Vec<u32> = counts.split(' ').filter_map(|w| w.parse().ok()).collect();
    assert!(n[0] > 0, "the service saved: {counts}, {masks} seen");
}

/// Opens a copy of `f` with every prefix of its log and gives what `seen` finds.
fn at_every_cut<T>(f: &Fx, seen: impl Fn(&Index) -> T) -> Vec<T> {
    let main = std::fs::read(&f.path).unwrap();
    let wal = std::fs::read(f.dir.path().join("index.db-wal")).unwrap();
    let frame = 24 + u32::from_be_bytes(wal[8..12].try_into().unwrap()) as usize;
    (0..=(wal.len() - 32) / frame)
        .map(|n| {
            let g = fixture();
            for (name, bytes) in [
                ("index.db", &main[..]),
                ("index.db-wal", &wal[..32 + n * frame]),
            ] {
                let p = g.dir.path().join(name);
                std::fs::write(&p, bytes).unwrap();
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
            }
            seen(&Index::open(&g.path).unwrap())
        })
        .collect()
}

/// A power cut in a change of the view: the row, the mask and the registration change together.
#[test]
fn a_change_of_the_view_cut_at_any_frame_never_pairs_the_new_view_with_the_old_mask() {
    let f = fixture();
    add(&mut Index::open(&f.path).unwrap(), "cam1", T);
    let c = Connection::open(&f.path).unwrap();
    c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); BEGIN; SELECT count(*) FROM cameras;")
        .unwrap();
    let mut idx = Index::open(&f.path).unwrap();
    let seen = |idx: &Index| {
        let s = idx.get_camera(&cam("cam1"), &[]).unwrap().unwrap();
        (
            s.record().streams().main.as_str().to_owned(),
            s.registration(),
            state(idx, "cam1"),
        )
    };
    let mut want = vec![seen(&idx)];
    for step in 0..6 {
        match step {
            0 | 3 => {
                let of = registration(&idx, "cam1");
                idx.save_learned_mask(&of, &vec![step; 30_000]).unwrap();
                want.push(seen(&idx));
                idx.save_mask_areas(&of, AreasRevision::default(), &[step; 3000])
                    .unwrap();
            }
            1 | 5 => drop(
                idx.upsert_camera(
                    &record("cam1", VIEWS[1 + usize::from(step == 5)]),
                    &[],
                    ms(T),
                )
                .unwrap(),
            ),
            _ => drop(idx.forget_view(&cam("cam1")).unwrap()),
        }
        want.push(seen(&idx));
    }
    let got = at_every_cut(&f, seen);
    let mut last = 0;
    for g in &got {
        let i = want.iter().position(|w| w == g).expect("a committed state");
        assert!(i >= last);
        last = i;
    }
    assert!(want.iter().all(|w| got.contains(w)));
    drop(c);
}

/// A power cut at any frame of migration 8 on a full registry: every camera is there, unchanged,
/// and each has a number of its own that the next start keeps.
#[test]
fn a_migration_of_a_full_registry_cut_at_any_frame_numbers_each_camera_once() {
    let f = fixture();
    let ids: Vec<String> = (0..wardenlens_index::MAX_CAMERAS)
        .map(|n| format!("cam{n}"))
        .collect();
    {
        let mut idx = Index::open(&f.path).unwrap();
        for id in &ids {
            idx.insert_camera(&record(id, "/main"), &[], ms(T)).unwrap();
        }
    }
    let c = Connection::open(&f.path).unwrap();
    c.execute_batch(
        "ALTER TABLE cameras DROP COLUMN motion_detect; ALTER TABLE cameras DROP COLUMN motion_method; ALTER TABLE cameras DROP COLUMN motion_sensitivity; ALTER TABLE cameras DROP COLUMN motion_device; \
             DROP TABLE motion_masks; ALTER TABLE cameras DROP COLUMN registration; \
         ALTER TABLE users DROP COLUMN must_change_password; PRAGMA user_version = 7; PRAGMA wal_checkpoint(TRUNCATE); BEGIN; SELECT count(*) FROM cameras;",
    )
    .unwrap();
    let numbers = |idx: &Index| {
        let all = idx.list_cameras(&[]).unwrap();
        assert_eq!(all.len(), ids.len());
        assert!(
            all.iter()
                .all(|s| s.created_at() == ms(T) && s.updated_at() == ms(T))
        );
        // Debug shows the number, the only part without a public getter.
        all.iter()
            .map(|s| {
                let text = format!("{:?}", s.registration());
                text.split("number: ").nth(1).unwrap().to_owned()
            })
            .collect::<std::collections::BTreeSet<_>>()
    };
    let first = numbers(&Index::open(&f.path).unwrap());
    assert_eq!(first.len(), ids.len(), "each its own");
    assert_eq!(numbers(&Index::open(&f.path).unwrap()), first, "kept");
    let got = at_every_cut(&f, numbers);
    assert!(got.len() > 3);
    assert!(got.iter().all(|n| n.len() == ids.len()));
    assert_eq!(got.last(), Some(&first));
    drop(c);
}
