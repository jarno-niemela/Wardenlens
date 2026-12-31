use std::fmt::Write as _;
use std::fs::File;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::Path;

use wardenlens_core::motion::{Mode, MotionMask};

use super::super::input::{CameraFiles, Segment};
use super::super::mask_file::{MaskFileError, append, create, line, load};
use super::super::taught::{Ranges, Taught};
use super::event::learned;

fn taught(bytes: &[u8], saw: &[(i64, i64)]) -> Taught {
    Taught::restored(MotionMask::from_bytes(bytes).unwrap(), Ranges(saw.to_vec()))
}

/// The masks that are written, in the order of the file.
fn saved(path: &Path) {
    let new = MotionMask::new().to_bytes();
    let mut file = create(path, &[]).unwrap();
    append(
        &mut file,
        "door",
        &[taught(learned(), &[(1, 5), (9, 9)]), taught(&new, &[])],
    )
    .unwrap();
    append(&mut file, "yard", &[taught(&new, &[(-3, 4)])]).unwrap();
    append(&mut file, "gate", &[]).unwrap();
}

#[test]
fn masks_come_back_as_they_were_stored() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("masks");
    saved(&path);
    let masks = load(&path).unwrap();
    let new = MotionMask::new().to_bytes();
    let expected = [
        ("door", learned(), vec![(1, 5), (9, 9)]),
        ("door", &new, vec![]),
        ("yard", &new, vec![(-3, 4)]),
    ];
    assert_eq!(masks.len(), 3);
    for ((name, taught), (camera, bytes, saw)) in masks.iter().zip(expected) {
        let kept = taught.to_keep();
        assert!(
            name == camera && kept.0 == bytes && kept.1.0 == saw,
            "{name}"
        );
    }
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

/// The mask as version 1 of its stored form: 25 instead of 26 bytes per cell, without the smaller hits.
fn version_1(mask: &[u8]) -> Vec<u8> {
    let mut head = mask[..12].to_vec();
    head[3] = 1;
    let mut cells = Vec::new();
    for cell in mask[16..].chunks(26) {
        cells.extend(&cell[..24]);
        cells.push(cell[24] & 0x8f);
    }
    let sum = head.iter().chain(&cells).fold(2_166_136_261_u32, |sum, b| {
        (sum ^ u32::from(*b)).wrapping_mul(16_777_619)
    });
    [&head[..], &sum.to_le_bytes(), &cells].concat()
}

/// A file from before #917. A mask that saw nothing is there when all video of a camera was held out.
#[test]
fn masks_of_version_1_are_read_and_a_learned_one_must_say_what_it_saw() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("masks");
    let new = MotionMask::new().to_bytes();
    let read = |mask: &[u8], saw: &str| {
        let mut hex = String::new();
        for byte in version_1(mask) {
            write!(hex, "{byte:02x}").unwrap();
        }
        assert_eq!(hex.len(), 2 * 38_416);
        let json =
            format!("{{\"camera\":\"door\",\"saw\":{saw},\"complete\":true,\"mask\":\"{hex}\"}}");
        let text = format!("wardenlens replay masks 1\n{}\n", line(&json));
        std::fs::write(&path, text).unwrap();
        load(&path)
    };
    let areas = |mask: &MotionMask| [Mode::Day, Mode::Infrared].map(|mode| mask.area(mode));
    for (mask, saw) in [(&new[..], "[]"), (&new, "[[1,5]]"), (learned(), "[[1,5]]")] {
        let masks = read(mask, saw).unwrap();
        let kept = MotionMask::from_bytes(&masks[0].1.to_keep().0).unwrap();
        let expected = MotionMask::from_bytes(mask).unwrap();
        assert_eq!((masks.len(), areas(&kept)), (1, areas(&expected)), "{saw}");
    }
    let refused = read(learned(), "[]");
    assert!(matches!(refused, Err(MaskFileError::Line(2))));
}

#[test]
fn a_damaged_file_is_refused_with_its_line() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("masks");
    saved(&path);
    let good = std::fs::read_to_string(&path).unwrap();
    let whole = good.lines().nth(3).unwrap();
    // The sum must fit, so that what stands in the line is looked at.
    let json = whole.split_once(' ').unwrap().1;
    let with = |old: &str, new: &str| {
        assert!(json.contains(old), "{old}");
        good.replace(whole, &line(&json.replace(old, new)))
    };
    let read = |text: &str| {
        std::fs::write(&path, text).unwrap();
        load(&path).map(|masks| masks.len())
    };
    for text in ["", "x", "[]", whole] {
        assert!(matches!(read(text), Err(MaskFileError::Format)), "{text}");
    }
    for (old, new) in [
        ("\"camera\":\"yard\"", "\"camera\":1"),
        ("[[-3,4]]", "[[4,-3]]"),
        ("[[-3,4]]", "[[4]]"),
        ("[[-3,4]]", "[[4,5,6]]"),
        ("[[-3,4]]", "[[4,\"5\"]]"),
        ("[[-3,4]]", "3"),
        // Without the time it saw, a mask could judge what it learned from.
        ("\"saw\"", "\"see\""),
        ("\"mask\":\"", "\"mask\":\"0"),
        ("\"mask\":\"", "\"mask\":\"x0"),
        ("\"mask\":\"", "\"mask\":\"+1"),
        ("\"complete\"", "\"whole\""),
        ("true", "1"),
        ("}", ""),
    ] {
        let text = with(old, new);
        assert!(matches!(read(&text), Err(MaskFileError::Line(4))), "{new}");
    }
    // One digit of a time, and of the sum itself.
    let sum = whole.split_once(' ').unwrap().0;
    let other = if sum.starts_with('0') { "1" } else { "0" };
    for damaged in [
        whole.replace("[[-3,4]]", "[[-3,5]]"),
        format!("{other}{}", &whole[1..]),
        json.to_owned(),
        whole.replacen(' ', "", 1),
    ] {
        let text = good.replace(whole, &damaged);
        assert!(
            matches!(read(&text), Err(MaskFileError::Line(4))),
            "{damaged:.60}"
        );
    }
    // One byte more is not the stored form.
    let text = with("\"mask\":\"", "\"mask\":\"00");
    let result = read(&text);
    assert!(
        matches!(result, Err(MaskFileError::Mask { line: 4, .. })),
        "{result:?}"
    );
    assert!(matches!(read(&good), Ok(3)));
    let missing = load(&dir.path().join("none"));
    assert!(matches!(missing, Err(MaskFileError::Read(_))));
}

fn camera(paths: &[&Path]) -> Vec<CameraFiles> {
    let segments = paths.iter().map(|path| Segment {
        path: path.to_path_buf(),
        start: 0,
    });
    vec![CameraFiles {
        name: "door".to_owned(),
        segments: segments.collect(),
    }]
}

/// A file there would be foreign to the recorder.
#[test]
fn a_mask_file_is_not_put_among_the_recordings() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("recordings");
    let day = root.join("door/2026-01-31");
    let (other, away) = (dir.path().join("clips"), dir.path().join("away"));
    for made in [&day, &other.join("deep"), &away] {
        std::fs::create_dir_all(made).unwrap();
    }
    symlink(&day, away.join("link")).unwrap();
    let recording = day.join("134500-000.mp4");
    let clip = other.join("clip.mp4");
    let gone = away.join("gone/clip.mp4");
    let cameras = camera(&[&gone, &recording, &clip]);
    for (path, is_refused) in [
        (day.join("masks"), true),
        (root.join("door/masks"), true),
        (root.join("masks"), true),
        (away.join("link/masks"), true),
        (other.join("masks"), true),
        (other.join("deep/masks"), true),
        (away.join("masks"), false),
        (dir.path().join("masks"), false),
        (dir.path().join("recordings-masks"), false),
    ] {
        let result = create(&path, &cameras);
        if is_refused {
            let is_right = matches!(result, Err(MaskFileError::AmongRecordings));
            assert!(is_right, "{path:?}");
        } else {
            assert!(result.is_ok(), "{path:?} {result:?}");
        }
        assert_eq!(path.exists(), !is_refused, "{path:?}");
    }
}

/// A file of another name in the directory of a day says nothing about the others in it.
#[test]
fn one_recording_is_enough_to_know_a_directory_of_the_recorder() {
    let dir = tempfile::tempdir().unwrap();
    let day = dir.path().join("door/2026-01-31");
    std::fs::create_dir_all(&day).unwrap();
    let [clip, recording] = ["clip.mp4", "134500-000.mp4"].map(|name| day.join(name));
    let place = dir.path().join("door/masks");
    for order in [[&*clip, &*recording], [&*recording, &*clip]] {
        let result = create(&place, &camera(&order));
        let is_right = matches!(result, Err(MaskFileError::AmongRecordings));
        assert!(is_right, "{order:?} {result:?}");
    }
}

#[test]
fn a_mask_file_never_replaces_another_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("masks");
    std::fs::write(&path, "mine").unwrap();
    let place = dir.path().join("none/masks");
    for path in [&path, &place] {
        assert!(matches!(create(path, &[]), Err(MaskFileError::Create(_))));
    }
    assert_eq!(std::fs::read(&path).unwrap(), b"mine");
}

/// A full disk is not silent. The file is opened for reading only here, so that a write fails.
#[test]
fn a_mask_that_cannot_be_written_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("masks");
    std::fs::write(&path, "").unwrap();
    let mut file = File::open(&path).unwrap();
    let result = append(&mut file, "door", &[Taught::default()]);
    assert!(matches!(result, Err(MaskFileError::Write(_))));
}
