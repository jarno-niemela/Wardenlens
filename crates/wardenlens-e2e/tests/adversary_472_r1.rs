//! Adversary round 1 for #472: the baseline store through its public API, and the committed baselines.

#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    reason = "helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

use std::fs;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use wardenlens_e2e::baseline::{
    self, BaselineError, Baselines, MATRIX_WIDTHS, Outcome, audit, baselines_dir, bless_requested,
    parse_sidecar, used_names,
};
use wardenlens_e2e::png::{self, Image};

const V1: &str = "Google Chrome 158.0.8127.36";
const V2: &str = "Google Chrome 159.0.1.2";

fn solid(w: u32, h: u32, px: [u8; 4]) -> Image {
    Image::new(w, h, px.repeat(usize::try_from(w * h).unwrap())).unwrap()
}

struct Rig {
    dir: tempfile::TempDir,
}

impl Rig {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("baselines")).unwrap();
        Self { dir }
    }
    fn baselines(&self) -> PathBuf {
        self.dir.path().join("baselines")
    }
    fn diffs(&self) -> PathBuf {
        self.dir.path().join("diffs")
    }
    fn store(&self, bless: bool, version: &str) -> Baselines {
        Baselines::new(self.baselines(), self.diffs(), bless, version)
    }
}

// ---- the committed set ----

/// Every committed baseline decodes, is `<width>x800` as its name says, and its sidecar is one valid line.
/// The audit only checks names; a baseline shot at the wrong width would pass it.
#[test]
fn every_committed_baseline_decodes_at_the_size_its_name_says() {
    let dir = baselines_dir();
    let diffs = tempfile::tempdir().unwrap();
    for name in used_names() {
        let bytes = fs::read(dir.join(format!("{name}.png"))).unwrap();
        let image = png::decode(&bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
        let width: u32 = name.split('.').nth(1).unwrap().parse().unwrap();
        assert!(MATRIX_WIDTHS.contains(&width), "{name}");
        assert_eq!((image.width(), image.height()), (width, 800), "{name}");
        let sidecar = fs::read(dir.join(format!("{name}.chrome"))).unwrap();
        parse_sidecar(&sidecar).unwrap_or_else(|e| panic!("{name}: {e}"));
        // A committed baseline matches itself through the store (byte fast path, sidecar present).
        let store = Baselines::new(dir.clone(), diffs.path().to_owned(), false, V1);
        assert_eq!(
            store.check(&name, &bytes).unwrap(),
            Outcome::Matched,
            "{name}"
        );
    }
    audit(&dir, &used_names()).unwrap();
}

/// Light and dark are different pictures at every width (a theme switch that did nothing would bless two
/// identical shots).
#[test]
fn the_committed_light_and_dark_baselines_differ_at_every_width() {
    let dir = baselines_dir();
    for width in MATRIX_WIDTHS {
        let light = fs::read(dir.join(format!("shell.{width}.light.png"))).unwrap();
        let dark = fs::read(dir.join(format!("shell.{width}.dark.png"))).unwrap();
        let (l, d) = (png::decode(&light).unwrap(), png::decode(&dark).unwrap());
        assert!(
            matches!(
                wardenlens_e2e::compare::compare(&l, &d),
                wardenlens_e2e::compare::Verdict::Mismatch(_)
            ),
            "{width}: light and dark are the same picture"
        );
    }
}

/// Neighbouring widths are not the same picture either (each width was really shot at that width).
#[test]
fn no_two_committed_baselines_are_byte_identical() {
    let dir = baselines_dir();
    let names = used_names();
    let bytes: Vec<Vec<u8>> = names
        .iter()
        .map(|n| fs::read(dir.join(format!("{n}.png"))).unwrap())
        .collect();
    for i in 0..bytes.len() {
        for j in (i + 1)..bytes.len() {
            assert_ne!(bytes[i], bytes[j], "{} and {}", names[i], names[j]);
        }
    }
}

// ---- sidecar repair ----

/// The rustdoc of `check`: "a bless run ... rewrites a missing or unreadable sidecar next to one that
/// matches". A sidecar over the 256-byte bound is unreadable; a bless must repair it like any other bad
/// sidecar (and a plain run must name the blessing command, as every other sidecar failure does).
#[test]
fn bless_repairs_an_oversized_sidecar_next_to_a_matching_png() {
    let rig = Rig::new();
    let bytes = png::encode(&solid(4, 3, [9, 9, 9, 255]));
    fs::write(rig.baselines().join("p.1.light.png"), &bytes).unwrap();
    fs::write(rig.baselines().join("p.1.light.chrome"), "x".repeat(300)).unwrap();

    let plain = rig.store(false, V1).check("p.1.light", &bytes).unwrap_err();
    assert!(
        plain.to_string().contains(baseline::BLESS_COMMAND),
        "an oversized sidecar names no way out: {plain}"
    );

    let blessed = rig.store(true, V1).check("p.1.light", &bytes);
    assert!(
        matches!(blessed, Ok(Outcome::Blessed(_))),
        "bless left an oversized sidecar in place: {blessed:?}"
    );
    assert_eq!(
        fs::read_to_string(rig.baselines().join("p.1.light.chrome")).unwrap(),
        format!("{V1}\n")
    );
}

/// The same with an exactly-at-the-bound sidecar of 256 bytes of a single line: accepted (boundary).
#[test]
fn a_sidecar_of_exactly_the_bound_is_read() {
    let rig = Rig::new();
    let bytes = png::encode(&solid(4, 3, [9, 9, 9, 255]));
    fs::write(rig.baselines().join("p.1.light.png"), &bytes).unwrap();
    let line = format!("{}\n", "v".repeat(255));
    assert_eq!(line.len(), 256);
    fs::write(rig.baselines().join("p.1.light.chrome"), &line).unwrap();
    assert_eq!(
        rig.store(false, V1).check("p.1.light", &bytes).unwrap(),
        Outcome::Matched
    );
}

/// Sidecar forms: CRLF is a control character (refused), a trailing blank line is two lines.
#[test]
fn sidecar_line_forms_are_each_decided() {
    assert!(parse_sidecar(b"v\r\n").is_err(), "CRLF");
    assert!(parse_sidecar(b"v\n\n").is_err(), "trailing blank line");
    assert!(parse_sidecar(b"\n").is_err(), "empty line");
    assert!(parse_sidecar(b"   \n").is_err(), "blank line");
    assert!(parse_sidecar(b"v").is_ok(), "no newline");
    assert!(parse_sidecar(b"v\0").is_err(), "NUL");
    assert!(parse_sidecar("v\u{85}".as_bytes()).is_err(), "NEL");
    assert!(parse_sidecar(&[0xff, b'\n']).is_err(), "not UTF-8");
}

// ---- bless in CI ----

/// ADR 0011 section 6: "Blessing is refused when `CI=true` or `GITHUB_ACTIONS` is set." Set, even to the empty
/// string, is set.
#[test]
fn bless_is_refused_when_github_actions_is_set_even_empty() {
    let get = |k: &str| match k {
        "WARDENLENS_BLESS" => Some("1".to_owned()),
        "GITHUB_ACTIONS" => Some(String::new()),
        _ => None,
    };
    assert!(
        matches!(
            bless_requested(get),
            Err(BaselineError::BlessInCi {
                variable: "GITHUB_ACTIONS"
            })
        ),
        "an empty GITHUB_ACTIONS let a bless through"
    );
}

// ---- hostile files in the directories ----

fn mkfifo(path: &std::path::Path) {
    let status = std::process::Command::new("mkfifo")
        .arg(path)
        .status()
        .unwrap();
    assert!(status.success());
}

/// A FIFO where a baseline belongs (a stray file in the directory) must fail, not hang the run: P3, every open
/// of such a path is non-blocking and checks for a regular file. Hang guard: a thread and `recv_timeout`.
#[test]
fn a_fifo_in_place_of_a_baseline_fails_instead_of_hanging() {
    let rig = Rig::new();
    mkfifo(&rig.baselines().join("p.1.light.png"));
    let store = rig.store(false, V1);
    let bytes = png::encode(&solid(4, 3, [9, 9, 9, 255]));
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let r = store.check("p.1.light", &bytes);
        let _sent = tx.send(r.is_err());
    });
    let got = rx.recv_timeout(Duration::from_secs(20));
    if got.is_err() {
        // Unblock the stuck open so the thread can end.
        let _w = fs::OpenOptions::new()
            .write(true)
            .open(rig.baselines().join("p.1.light.png"));
    }
    assert_eq!(got, Ok(true), "check hung on a FIFO baseline");
}

/// A FIFO where a sidecar belongs must fail, not hang.
#[test]
fn a_fifo_in_place_of_a_sidecar_fails_instead_of_hanging() {
    let rig = Rig::new();
    let bytes = png::encode(&solid(4, 3, [9, 9, 9, 255]));
    fs::write(rig.baselines().join("p.1.light.png"), &bytes).unwrap();
    mkfifo(&rig.baselines().join("p.1.light.chrome"));
    let store = rig.store(false, V1);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let r = store.check("p.1.light", &bytes);
        let _sent = tx.send(r.is_err());
    });
    let got = rx.recv_timeout(Duration::from_secs(20));
    if got.is_err() {
        let _w = fs::OpenOptions::new()
            .write(true)
            .open(rig.baselines().join("p.1.light.chrome"));
    }
    assert_eq!(got, Ok(true), "check hung on a FIFO sidecar");
}

/// A symlink planted at the predictable temporary name in the diff directory must not be written through
/// (the toolchain-clobber class): the target outside the directory stays byte-identical.
#[test]
fn a_failure_never_writes_through_a_symlink_at_the_temporary_name() {
    let rig = Rig::new();
    let victim = rig.dir.path().join("victim");
    fs::write(&victim, b"precious").unwrap();
    fs::create_dir(rig.diffs()).unwrap();
    let tmp = rig
        .diffs()
        .join(format!(".p.1.light.actual.png.tmp-{}", std::process::id()));
    std::os::unix::fs::symlink(&victim, &tmp).unwrap();

    let old = png::encode(&solid(4, 3, [9, 9, 9, 255]));
    let new = png::encode(&solid(4, 3, [200, 9, 9, 255]));
    fs::write(rig.baselines().join("p.1.light.png"), &old).unwrap();
    fs::write(rig.baselines().join("p.1.light.chrome"), format!("{V1}\n")).unwrap();
    let _failed = rig.store(false, V1).check("p.1.light", &new).unwrap_err();
    assert_eq!(
        fs::read(&victim).unwrap(),
        b"precious",
        "wrote through the symlink"
    );
}

/// The same for a bless: the baseline's temporary file name is predictable too.
#[test]
fn a_bless_never_writes_through_a_symlink_at_the_temporary_name() {
    let rig = Rig::new();
    let victim = rig.dir.path().join("victim");
    fs::write(&victim, b"precious").unwrap();
    let tmp = rig
        .baselines()
        .join(format!(".p.1.light.png.tmp-{}", std::process::id()));
    std::os::unix::fs::symlink(&victim, &tmp).unwrap();
    let new = png::encode(&solid(4, 3, [200, 9, 9, 255]));
    let _r = rig.store(true, V2).check("p.1.light", &new);
    assert_eq!(
        fs::read(&victim).unwrap(),
        b"precious",
        "wrote through the symlink"
    );
}

// ---- misc ----

/// A bless of a missing baseline when the screenshot differs from nothing: the written PNG is the screenshot
/// byte for byte (no re-encoding, so the byte fast path works next time) and the next plain run matches.
#[test]
fn a_blessed_baseline_matches_the_next_plain_run_by_bytes() {
    let rig = Rig::new();
    let shot = png::encode(&solid(7, 2, [1, 2, 3, 255]));
    let r = rig.store(true, V2).check("p.7.dark", &shot).unwrap();
    assert!(matches!(r, Outcome::Blessed(_)));
    assert_eq!(
        fs::read(rig.baselines().join("p.7.dark.png")).unwrap(),
        shot
    );
    assert_eq!(
        rig.store(false, V2).check("p.7.dark", &shot).unwrap(),
        Outcome::Matched
    );
    audit(&rig.baselines(), &["p.7.dark".to_owned()]).unwrap();
}
