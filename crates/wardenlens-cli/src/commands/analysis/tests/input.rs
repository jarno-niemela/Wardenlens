use std::fmt::Write as _;
use std::path::PathBuf;

use super::super::input::{CameraFiles, InputError, Segment, file_list, read};
use super::START;

fn segment(path: &str, start: i64) -> Segment {
    Segment {
        path: PathBuf::from(path),
        start,
    }
}

#[test]
fn a_list_gives_the_files_of_each_camera_in_the_order_of_the_list() {
    let list = format!(
        "b {START} /x/with a space.mp4\n\na - rec/cam/2026-01-31/134500-042.mp4\r\nb\t{}\t/x/2.mp4\n",
        START + 1
    );
    let camera = |name: &str, segments| CameraFiles {
        name: name.to_owned(),
        segments,
    };
    let expected = vec![
        camera(
            "b",
            vec![
                segment("/x/with a space.mp4", START),
                segment("/x/2.mp4", START + 1),
            ],
        ),
        camera(
            "a",
            vec![segment("rec/cam/2026-01-31/134500-042.mp4", START + 42)],
        ),
    ];
    assert_eq!(file_list(list.as_bytes()).unwrap(), expected);
}

#[test]
fn a_wrong_line_is_named_by_its_number() {
    let long = format!("{} 1 x", "n".repeat(65));
    for (line, why) in [
        ("cam 1", "expected CAMERA START PATH"),
        ("cam", "expected CAMERA START PATH"),
        (long.as_str(), "a camera name is"),
        ("10.0.0.1 1 x", "a camera name is"),
        ("a/b 1 x", "a camera name is"),
        ("cam soon x", "not a time in milliseconds"),
        ("cam -5 x", "not a time in milliseconds"),
        ("cam - x.mp4", "not one of the recorder"),
        (
            "cam - cam/2026-02-30/134500-042.mp4",
            "not one of the recorder",
        ),
        (
            "ok 1769867100000 x",
            "does not start after the one before it",
        ),
        (
            "ok 1769867099999 x",
            "does not start after the one before it",
        ),
    ] {
        let list = format!("ok {START} first\n{line}\n");
        let text = file_list(list.as_bytes()).unwrap_err().to_string();
        assert!(text.starts_with("line 2 "), "{line}: {text}");
        assert!(text.contains(why), "{line}: {text}");
    }
    let not_text = file_list(b"ok 1769867100000 \xff\n")
        .unwrap_err()
        .to_string();
    assert!(not_text.contains("not UTF-8"), "{not_text}");
    assert!(file_list(format!("{} {START} x", "n".repeat(64)).as_bytes()).is_ok());
}

/// 16 times as many cameras take about 16 times as long, not 256 times as with a search through all cameras for each line.
#[test]
fn a_list_can_name_many_cameras() {
    let list = |count: usize| {
        let mut list = String::new();
        for n in 0..count {
            writeln!(list, "c{n} {START} x").unwrap();
        }
        list
    };
    let time = |count: usize, list: &str| {
        let started = std::time::Instant::now();
        assert_eq!(file_list(list.as_bytes()).unwrap().len(), count);
        started.elapsed()
    };
    let (few, many) = (list(5000), list(80_000));
    // The shortest of 5, in turns, so that a busy computer slows both.
    let times = [(); 5].map(|()| (time(5000, &few), time(80_000, &many)));
    let few = times.iter().map(|(few, _)| *few).min().unwrap();
    let many = times.iter().map(|(_, many)| *many).min().unwrap();
    assert!(many < few * 64, "{few:?} {many:?}");
}

#[test]
fn a_list_without_files_is_an_error() {
    assert!(matches!(file_list(b" \n\n"), Err(InputError::NoFiles)));
}

#[test]
fn a_list_is_read_up_to_64_mib() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("list");
    let file = std::fs::File::create(&path).unwrap();
    let limit = 64 * 1024 * 1024;
    file.set_len(limit).unwrap();
    assert_eq!(read(&path, "it").unwrap().len(), 64 * 1024 * 1024);
    file.set_len(limit + 1).unwrap();
    assert!(matches!(read(&path, "it"), Err(InputError::TooLarge("it"))));
    let missing = read(&dir.path().join("none"), "it");
    assert!(matches!(missing, Err(InputError::Read { what: "it", .. })));
}
