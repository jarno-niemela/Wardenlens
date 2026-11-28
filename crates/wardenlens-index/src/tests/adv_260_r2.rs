//! Adversary round 2 for #260: the confirmation count of `settle_refusal` restarts on a sidecar
//! change or a vanished sidecar. Stable damage next to sidecars that keep changing must end in
//! `SidecarsChanging` (nothing modified, "try again") within `MAX_CLASSIFY_ATTEMPTS`, never loop
//! and never report damage on a judgement that crossed a change; a restart must really restart.

use std::os::unix::fs::FileExt;

use wardenlens_core::storage::{SegmentIndex, Tier};

use super::*;
use crate::error::IndexError;
use crate::open::{CONFIRMATIONS, MAX_CLASSIFY_ATTEMPTS, Stage};

fn write_private(p: &std::path::Path, bytes: &[u8]) {
    std::fs::write(p, bytes).unwrap();
    chmod(p, 0o600);
}

fn sidecar(f: &Fixture, suffix: &str) -> std::path::PathBuf {
    let mut n = f.path.as_os_str().to_owned();
    n.push(suffix);
    n.into()
}

/// A closed WAL-mode index with rows whose page at 8192 is overwritten: `Damaged`, stably.
fn damaged_index() -> (Fixture, Vec<u8>) {
    let (f, mut idx) = open_new();
    for k in 0..40 {
        idx.insert(&rec("c", BASE + k * 10_000, 1000, 10, 1), Tier::Hot)
            .unwrap();
    }
    drop(idx);
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&f.path)
        .unwrap();
    file.write_all_at(&[0xff; 64], 8192).unwrap();
    drop(file);
    let bytes = std::fs::read(&f.path).unwrap();
    (f, bytes)
}

fn toggle(p: &std::path::Path) {
    if p.exists() {
        std::fs::remove_file(p).unwrap();
    } else {
        write_private(p, b"");
    }
}

fn open_hooked(f: &Fixture, mut hook: impl FnMut(Stage)) -> Result<Index, IndexError> {
    Index::open_with_hooks(
        &f.path,
        crate::migrate::MIGRATIONS,
        || {},
        crate::open::BUSY_TIMEOUT,
        &mut hook,
    )
}

fn ro_hooked(
    f: &Fixture,
    mut hook: impl FnMut(Stage),
) -> Result<crate::readonly::ReadOnlyIndex, IndexError> {
    crate::readonly::open_read_only_hooked(
        &f.path,
        crate::migrate::MIGRATIONS,
        || {},
        || {},
        &mut hook,
    )
}

/// Which opener a scenario drives.
#[derive(Clone, Copy, Debug)]
enum Opener {
    ReadWrite,
    ReadOnly,
}

fn drive(which: Opener, f: &Fixture, hook: impl FnMut(Stage)) -> Result<(), IndexError> {
    match which {
        Opener::ReadWrite => open_hooked(f, hook).map(drop),
        Opener::ReadOnly => ro_hooked(f, hook).map(drop),
    }
}

/// Every judgement crosses a `-shm` change: none is trusted, so neither damage nor success is
/// reported; the bound ends it in `ChangingWhileUnverified` after exactly `MAX_CLASSIFY_ATTEMPTS`, and the
/// main file is untouched.
#[test]
fn stable_damage_with_a_sidecar_changing_under_every_judgement_ends_in_changing_while_unverified() {
    for which in [Opener::ReadWrite, Opener::ReadOnly] {
        let (f, bytes) = damaged_index();
        let shm = sidecar(&f, "-shm");
        let mut judged = 0_u32;
        let err = drive(which, &f, |stage| match stage {
            Stage::BeforeRead(_) => judged += 1,
            Stage::AfterRead(_) => toggle(&shm),
        })
        .unwrap_err();
        assert!(
            matches!(err, IndexError::ChangingWhileUnverified),
            "{which:?}: {err:?}"
        );
        assert_eq!(judged, MAX_CLASSIFY_ATTEMPTS, "{which:?}");
        assert_eq!(std::fs::read(&f.path).unwrap(), bytes, "{which:?}");
    }
}

/// A change under every other judgement: the count restarts each time and never reaches
/// `CONFIRMATIONS` (3) inside 8 attempts, so the open ends in `ChangingWhileUnverified`, bounded.
#[test]
fn stable_damage_with_a_sidecar_changing_every_other_judgement_is_bounded() {
    for which in [Opener::ReadWrite, Opener::ReadOnly] {
        let (f, bytes) = damaged_index();
        let shm = sidecar(&f, "-shm");
        let mut judged = 0_u32;
        let err = drive(which, &f, |stage| match stage {
            Stage::BeforeRead(_) => judged += 1,
            Stage::AfterRead(n) if n % 2 == 0 => toggle(&shm),
            Stage::AfterRead(_) => {}
        })
        .unwrap_err();
        assert!(
            matches!(err, IndexError::ChangingWhileUnverified),
            "{which:?}: {err:?}"
        );
        assert_eq!(judged, MAX_CLASSIFY_ATTEMPTS, "{which:?}");
        assert_eq!(std::fs::read(&f.path).unwrap(), bytes, "{which:?}");
    }
}

/// One change, then the sidecars settle: damage is reported after the change plus
/// `CONFIRMATIONS` consecutive judgements, not before.
#[test]
fn stable_damage_after_one_sidecar_change_is_reported_after_the_full_confirmations() {
    for which in [Opener::ReadWrite, Opener::ReadOnly] {
        let (f, bytes) = damaged_index();
        let shm = sidecar(&f, "-shm");
        let mut judged = 0_u32;
        let err = drive(which, &f, |stage| match stage {
            Stage::BeforeRead(_) => judged += 1,
            Stage::AfterRead(0) => toggle(&shm),
            Stage::AfterRead(_) => {}
        })
        .unwrap_err();
        assert!(matches!(err, IndexError::Damaged), "{which:?}: {err:?}");
        assert_eq!(judged, 1 + CONFIRMATIONS, "{which:?}");
        assert_eq!(std::fs::read(&f.path).unwrap(), bytes, "{which:?}");
    }
}

/// A `-wal` that vanishes between the read of the sidecars and its open (`Step::Vanished`)
/// restarts the count too: two damage verdicts, a vanish, two more, ... never three in a row,
/// so the bounded loop ends in `ChangingWhileUnverified`. Without the restart the fourth judgement
/// would report `Damaged` across a state change.
#[test]
fn a_vanished_wal_restarts_the_confirmation_count() {
    for which in [Opener::ReadWrite, Opener::ReadOnly] {
        let (f, bytes) = damaged_index();
        let wal = sidecar(&f, "-wal");
        let mut judged = 0_u32;
        let err = drive(which, &f, |stage| match stage {
            Stage::BeforeRead(n) => {
                judged += 1;
                if n % 3 == 2 {
                    write_private(&wal, &[0xab; 64]);
                }
            }
            Stage::AfterRead(n) if n % 3 == 2 => std::fs::remove_file(&wal).unwrap(),
            Stage::AfterRead(_) => {}
        })
        .unwrap_err();
        assert!(
            matches!(err, IndexError::ChangingWhileUnverified),
            "{which:?}: {err:?}"
        );
        assert_eq!(judged, MAX_CLASSIFY_ATTEMPTS, "{which:?}");
        assert_eq!(std::fs::read(&f.path).unwrap(), bytes, "{which:?}");
        assert!(!wal.exists());
    }
}

/// A content verdict, then an operational one (busy-like: a stray `-journal` appears and stays,
/// which is not a content verdict): the operational refusal stands at once and is not masked by
/// the pending confirmations.
#[test]
fn an_operational_refusal_after_a_content_verdict_stands_at_once() {
    for which in [Opener::ReadWrite, Opener::ReadOnly] {
        let (f, _bytes) = damaged_index();
        let journal = sidecar(&f, "-journal");
        let mut judged = 0_u32;
        let err = drive(which, &f, |stage| match stage {
            Stage::BeforeRead(1) => {
                judged += 1;
                write_private(&journal, b"");
            }
            Stage::BeforeRead(_) => judged += 1,
            Stage::AfterRead(_) => {}
        })
        .unwrap_err();
        assert!(
            matches!(err, IndexError::StraySidecar { suffix: "-journal" }),
            "{which:?}: {err:?}"
        );
        assert_eq!(judged, 2, "{which:?}");
        std::fs::remove_file(&journal).unwrap();
    }
}

/// A sound index read while a sidecar flaps on every judgement is still opened (the first
/// sound judgement wins; the reset never turns success into a refusal), and loses nothing.
#[test]
fn a_sound_index_with_a_flapping_sidecar_still_opens() {
    let (f, mut idx) = open_new();
    for k in 0..5 {
        idx.insert(&rec("c", BASE + k * 10_000, 1000, 10, 1), Tier::Hot)
            .unwrap();
    }
    drop(idx);
    let shm = sidecar(&f, "-shm");
    let idx = open_hooked(&f, |stage| {
        if matches!(stage, Stage::AfterRead(_)) {
            toggle(&shm);
        }
    })
    .unwrap();
    let n = idx
        .list(&cam("c"), ts(0), ts(i64::MAX), 1000, None)
        .unwrap()
        .items
        .len();
    assert_eq!(n, 5);
}
