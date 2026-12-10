//! Unit tests of the baseline store: names, sidecars, the bless switch and its refusal in CI, the comparison
//! and its messages, the bless rules (never inside the tolerance, PNG then sidecar, orphans), and the audit of
//! the directory, including the committed one. No Chrome: the PNGs are drawn here.

use std::path::Path;

use super::*;

fn solid(w: u32, h: u32, px: [u8; 4]) -> Image {
    Image::new(w, h, px.repeat(usize::try_from(w * h).unwrap())).unwrap()
}

fn with_pixel(img: &Image, x: u32, y: u32, px: [u8; 4]) -> Image {
    let mut rgba = img.rgba().to_vec();
    let i = usize::try_from((y * img.width() + x) * 4).unwrap();
    rgba[i..i + 4].copy_from_slice(&px);
    Image::new(img.width(), img.height(), rgba).unwrap()
}

const V1: &str = "Google Chrome 158.0.8127.36";
const V2: &str = "Google Chrome 159.0.1.2";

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
    fn put(&self, name: &str, png_bytes: &[u8], sidecar: Option<&str>) {
        fs::write(self.baselines().join(format!("{name}.png")), png_bytes).unwrap();
        if let Some(s) = sidecar {
            fs::write(self.baselines().join(format!("{name}.chrome")), s).unwrap();
        }
    }
    fn files(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir).map_or_else(
            |_| Vec::new(),
            |d| {
                d.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .collect()
            },
        );
        v.sort();
        v
    }
}

fn base() -> Image {
    solid(6, 5, [200, 200, 200, 255])
}

fn message(r: Result<Outcome, BaselineError>) -> String {
    r.unwrap_err().to_string()
}

// ---- names ----

#[test]
fn the_matrix_names_are_the_ten_shots_in_order() {
    assert_eq!(
        matrix_names("shell"),
        [
            "shell.360.light",
            "shell.360.dark",
            "shell.768.light",
            "shell.768.dark",
            "shell.1280.light",
            "shell.1280.dark",
            "shell.1920.light",
            "shell.1920.dark",
            "shell.2560.light",
            "shell.2560.dark",
        ]
    );
    assert_eq!(used_names().len(), 10 * BASELINE_PAGES.len());
}

#[test]
fn only_plain_stems_are_names() {
    for good in ["shell.360.light", "a", "login.2560.dark", "x-y.1"] {
        assert!(valid_name(good), "{good}");
    }
    let long = "a".repeat(65);
    for bad in [
        "", ".hidden", "a..b", "../x", "a/b", "a\\b", "UP", "a b", "a\0b", "a\n", "é", &long,
    ] {
        assert!(!valid_name(bad), "{bad:?}");
    }
}

#[test]
fn a_bad_name_is_refused_before_any_file_is_touched() {
    let rig = Rig::new();
    let png_bytes = png::encode(&base());
    for bad in ["../evil", "a/b", ""] {
        let e = rig.store(true, V1).check(bad, &png_bytes).unwrap_err();
        assert!(matches!(e, BaselineError::BadName { .. }), "{bad}");
    }
    assert!(Rig::files(&rig.baselines()).is_empty());
    assert!(!rig.diffs().exists());
}

// ---- sidecars ----

#[test]
fn a_sidecar_is_one_line() {
    let long = "x".repeat(257);
    let cases: [(&[u8], Result<&str, SidecarProblem>); 11] = [
        (
            b"Google Chrome 158.0.8127.36\n",
            Ok("Google Chrome 158.0.8127.36"),
        ),
        (
            b"Google Chrome 158.0.8127.36",
            Ok("Google Chrome 158.0.8127.36"),
        ),
        (b"", Err(SidecarProblem::Empty)),
        (b"\n", Err(SidecarProblem::Empty)),
        (b"   \n", Err(SidecarProblem::Empty)),
        (b"a\nb\n", Err(SidecarProblem::ManyLines)),
        (b"a\n\n", Err(SidecarProblem::ManyLines)),
        (b"a\rb", Err(SidecarProblem::ControlCharacter)),
        (b"a\x1b[31mb", Err(SidecarProblem::ControlCharacter)),
        (b"\xff\xfe", Err(SidecarProblem::NotUtf8)),
        (long.as_bytes(), Err(SidecarProblem::TooLong)),
    ];
    for (input, expected) in cases {
        assert_eq!(
            parse_sidecar(input),
            expected.map(str::to_owned),
            "{input:?}"
        );
    }
}

#[test]
fn a_sidecar_round_trips() {
    assert_eq!(parse_sidecar(format_sidecar(V1).as_bytes()).unwrap(), V1);
    assert_eq!(format_sidecar(V1), format!("{V1}\n"));
}

// ---- the bless switch ----

#[test]
fn bless_is_exactly_one_and_refused_in_ci() {
    type Case = (
        Option<&'static str>,
        Option<&'static str>,
        Option<&'static str>,
    );
    let cases: [(Case, Result<bool, &str>); 17] = [
        ((None, None, None), Ok(false)),
        ((Some("1"), None, None), Ok(true)),
        ((Some("0"), None, None), Ok(false)),
        ((Some("true"), None, None), Ok(false)),
        ((Some(""), None, None), Ok(false)),
        ((Some("11"), None, None), Ok(false)),
        ((Some(" 1"), None, None), Ok(false)),
        ((Some("1"), Some("true"), None), Err("CI")),
        ((Some("1"), Some("1"), None), Err("CI")),
        ((Some("1"), Some("false"), None), Err("CI")),
        ((Some("1"), None, Some("true")), Err("GITHUB_ACTIONS")),
        ((Some("1"), Some("true"), Some("true")), Err("CI")),
        ((Some("1"), Some(""), None), Ok(true)),
        // Set at all is set (ADR 0011 section 6); `CI` is only refused when non-empty.
        ((Some("1"), None, Some("")), Err("GITHUB_ACTIONS")),
        ((Some("1"), Some(""), Some("")), Err("GITHUB_ACTIONS")),
        // Without the bless switch CI changes nothing: the run only compares.
        ((None, Some("true"), Some("true")), Ok(false)),
        ((Some("0"), Some("true"), None), Ok(false)),
    ];
    for ((bless, ci, gha), expected) in cases {
        let get = |k: &str| {
            match k {
                "WARDENLENS_BLESS" => bless,
                "CI" => ci,
                "GITHUB_ACTIONS" => gha,
                _ => None,
            }
            .map(str::to_owned)
        };
        match (bless_requested(get), expected) {
            (Ok(got), Ok(want)) => assert_eq!(got, want, "{bless:?} {ci:?} {gha:?}"),
            (Err(BaselineError::BlessInCi { variable }), Err(want)) => {
                assert_eq!(variable, want, "{bless:?} {ci:?} {gha:?}");
            }
            (got, want) => panic!("{bless:?} {ci:?} {gha:?}: {got:?} vs {want:?}"),
        }
    }
}

#[test]
fn the_refusal_names_the_variable_and_says_what_to_do() {
    let e = bless_requested(|k| match k {
        "WARDENLENS_BLESS" => Some("1".into()),
        "CI" => Some("true".into()),
        _ => None,
    })
    .unwrap_err();
    let m = e.to_string();
    assert!(
        m.contains("CI is set") && m.contains("developer machine"),
        "{m}"
    );
}

#[test]
fn the_run_takes_its_bless_switch_and_its_refusal_from_the_environment() {
    let vars = |bless: Option<&'static str>, ci: Option<&'static str>| {
        move |k: &str| {
            match k {
                "WARDENLENS_BLESS" => bless,
                "CI" => ci,
                _ => None,
            }
            .map(str::to_owned)
        }
    };
    let diffs = || PathBuf::from("/nonexistent-diffs");
    assert!(
        !Baselines::from_vars(vars(None, None), diffs(), V1)
            .unwrap()
            .blesses()
    );
    assert!(
        Baselines::from_vars(vars(Some("1"), None), diffs(), V1)
            .unwrap()
            .blesses()
    );
    assert!(matches!(
        Baselines::from_vars(vars(Some("1"), Some("true")), diffs(), V1).unwrap_err(),
        BaselineError::BlessInCi { variable: "CI" }
    ));
}

/// The gate marker (ADR 0011 section 9, #473 r3): cargo's `[env]` can put `WARDENLENS_BLESS=1` into the test process,
/// but it cannot remove the marker `scripts/gate-ui` exports, so a bless with the marker present at all (any value,
/// even empty) is refused, with or without CI variables; without a bless the marker changes nothing.
#[test]
fn a_bless_with_the_gate_marker_present_is_refused_whatever_its_value() {
    for marker in ["1", "0", "", "false", " "] {
        for ci in [None, Some("true")] {
            let get = |k: &str| match k {
                "WARDENLENS_BLESS" => Some("1".to_owned()),
                GATE_MARKER => Some(marker.to_owned()),
                "CI" => ci.map(str::to_owned),
                _ => None,
            };
            match bless_requested(get) {
                Err(BaselineError::BlessInGate { variable }) => assert_eq!(variable, GATE_MARKER),
                other => panic!("marker {marker:?} ci {ci:?}: {other:?}"),
            }
        }
    }
    let no_bless = |k: &str| (k == GATE_MARKER).then(|| "1".to_owned());
    assert!(!bless_requested(no_bless).unwrap());
    let other_bless = |k: &str| match k {
        "WARDENLENS_BLESS" => Some("0".to_owned()),
        GATE_MARKER => Some("1".to_owned()),
        _ => None,
    };
    assert!(!bless_requested(other_bless).unwrap());
}

#[test]
fn the_gate_refusals_name_the_marker_and_say_what_to_do() {
    let m = BaselineError::BlessInGate {
        variable: GATE_MARKER,
    }
    .to_string();
    assert!(
        m.contains("WARDENLENS_E2E_GATE is set") && m.contains("developer machine"),
        "{m}"
    );
    let m = BaselineError::FixtureWriteInGate {
        variable: GATE_MARKER,
    }
    .to_string();
    assert!(
        m.contains("WARDENLENS_E2E_GATE is set") && m.contains("outside the gate"),
        "{m}"
    );
}

#[test]
fn a_baselines_store_built_with_the_marker_refuses_a_bless() {
    let get = |k: &str| match k {
        "WARDENLENS_BLESS" => Some("1".to_owned()),
        GATE_MARKER => Some(String::new()),
        _ => None,
    };
    assert!(matches!(
        Baselines::from_vars(get, PathBuf::from("/nonexistent-diffs"), V1).unwrap_err(),
        BaselineError::BlessInGate { .. }
    ));
}

#[test]
fn the_fixture_write_is_refused_with_the_marker_present() {
    let vars = |write: Option<&'static str>, marker: Option<&'static str>| {
        move |k: &str| {
            match k {
                "WARDENLENS_WRITE_PNG_FIXTURE" => write,
                GATE_MARKER => marker,
                _ => None,
            }
            .map(str::to_owned)
        }
    };
    assert!(!fixture_write_requested(vars(None, None)).unwrap());
    assert!(!fixture_write_requested(vars(Some("0"), None)).unwrap());
    assert!(fixture_write_requested(vars(Some("1"), None)).unwrap());
    assert!(!fixture_write_requested(vars(None, Some("1"))).unwrap());
    assert!(!fixture_write_requested(vars(Some("yes"), Some("1"))).unwrap());
    for marker in ["1", "0", ""] {
        assert!(matches!(
            fixture_write_requested(vars(Some("1"), Some(marker))),
            Err(BaselineError::FixtureWriteInGate {
                variable: GATE_MARKER
            })
        ));
    }
}

// ---- check without bless ----

#[test]
fn identical_bytes_pass_without_decoding() {
    let rig = Rig::new();
    let bytes = png::encode(&base());
    rig.put("p.1.light", &bytes, Some(&format_sidecar(V1)));
    assert_eq!(
        rig.store(false, V1).check("p.1.light", &bytes).unwrap(),
        Outcome::Matched
    );
}

#[test]
fn a_missing_baseline_fails_and_names_the_command_and_writes_nothing() {
    let rig = Rig::new();
    let m = message(
        rig.store(false, V1)
            .check("p.1.light", &png::encode(&base())),
    );
    assert!(
        m.contains("p.1.light.png does not exist") && m.contains(BLESS_COMMAND),
        "{m}"
    );
    assert!(Rig::files(&rig.baselines()).is_empty());
    assert!(!rig.diffs().exists());
}

#[test]
fn a_missing_sidecar_fails_with_its_own_message_even_when_the_pixels_match() {
    let rig = Rig::new();
    let bytes = png::encode(&base());
    rig.put("p.1.light", &bytes, None);
    let m = message(rig.store(false, V1).check("p.1.light", &bytes));
    assert!(
        m.contains("baseline p.1.light.png has no p.1.light.chrome") && m.contains(BLESS_COMMAND),
        "{m}"
    );
    // Also for a picture inside the tolerance (the decode path).
    let near = png::encode(&with_pixel(&base(), 0, 0, [202, 200, 200, 255]));
    let m = message(rig.store(false, V1).check("p.1.light", &near));
    assert!(m.contains("has no p.1.light.chrome"), "{m}");
}

#[test]
fn an_invalid_sidecar_fails_even_when_the_pixels_match() {
    let rig = Rig::new();
    let bytes = png::encode(&base());
    for bad in ["", "a\nb\n", "a\x1bb"] {
        rig.put("p.1.light", &bytes, Some(bad));
        let m = message(rig.store(false, V1).check("p.1.light", &bytes));
        assert!(
            m.contains("not a one-line Chrome version string"),
            "{bad:?}: {m}"
        );
    }
}

#[test]
fn a_picture_inside_the_tolerance_passes_with_another_chrome_version() {
    let rig = Rig::new();
    rig.put(
        "p.1.light",
        &png::encode(&base()),
        Some(&format_sidecar(V1)),
    );
    let near = png::encode(&with_pixel(&base(), 2, 2, [202, 198, 200, 253]));
    assert_eq!(
        rig.store(false, V2).check("p.1.light", &near).unwrap(),
        Outcome::Matched
    );
    assert!(!rig.diffs().exists());
}

#[test]
fn a_mismatch_fails_writes_both_pictures_and_names_count_box_and_command() {
    let rig = Rig::new();
    rig.put(
        "p.1.light",
        &png::encode(&base()),
        Some(&format_sidecar(V1)),
    );
    let bad = with_pixel(
        &with_pixel(&base(), 1, 1, [0, 0, 0, 255]),
        4,
        3,
        [255, 0, 0, 255],
    );
    let bad_png = png::encode(&bad);
    let m = message(rig.store(false, V1).check("p.1.light", &bad_png));
    assert!(
        m.contains("2 pixel(s) differ by more than 2 per channel"),
        "{m}"
    );
    assert!(m.contains("x 1..=4, y 1..=3"), "{m}");
    assert!(m.contains(BLESS_COMMAND), "{m}");
    assert!(!m.contains("blessed with"), "same version: no note: {m}");
    assert_eq!(
        Rig::files(&rig.diffs()),
        ["p.1.light.actual.png", "p.1.light.diff.png"]
    );
    assert_eq!(
        fs::read(rig.diffs().join("p.1.light.actual.png")).unwrap(),
        bad_png
    );
    let diff = png::decode(&fs::read(rig.diffs().join("p.1.light.diff.png")).unwrap()).unwrap();
    assert_eq!(diff.pixel(1, 1), Some([255, 0, 0, 255]));
    assert_eq!(diff.pixel(0, 0), Some([50, 50, 50, 255]));
    // The baseline is not touched by a failing comparison.
    assert_eq!(
        fs::read(rig.baselines().join("p.1.light.png")).unwrap(),
        png::encode(&base())
    );
}

#[test]
fn a_different_chrome_version_adds_a_note_to_the_failure_and_changes_nothing_else() {
    let rig = Rig::new();
    rig.put(
        "p.1.light",
        &png::encode(&base()),
        Some(&format_sidecar(V1)),
    );
    let bad = png::encode(&with_pixel(&base(), 1, 1, [0, 0, 0, 255]));
    let same = message(rig.store(false, V1).check("p.1.light", &bad));
    let other = message(rig.store(false, V2).check("p.1.light", &bad));
    assert!(!same.contains("blessed with"));
    let note = format!(
        "baseline was blessed with {V1}, this is {V2}: re-bless if the diff is only anti-aliasing"
    );
    assert!(other.contains(&note), "{other}");
    assert_eq!(other.replace(&format!("; {note}"), ""), same);
}

#[test]
fn a_size_difference_fails_and_writes_only_the_screenshot() {
    let rig = Rig::new();
    rig.put(
        "p.1.light",
        &png::encode(&base()),
        Some(&format_sidecar(V1)),
    );
    let m = message(
        rig.store(false, V1)
            .check("p.1.light", &png::encode(&solid(7, 5, [200; 4]))),
    );
    assert!(
        m.contains("the screenshot is 7x5 and the baseline 6x5"),
        "{m}"
    );
    assert_eq!(Rig::files(&rig.diffs()), ["p.1.light.actual.png"]);
}

#[test]
fn a_screenshot_that_is_not_a_png_fails_and_is_never_blessed() {
    let rig = Rig::new();
    for bless in [false, true] {
        let e = rig
            .store(bless, V1)
            .check("p.1.light", b"not a png")
            .unwrap_err();
        assert!(matches!(e, BaselineError::ActualUnreadable { .. }), "{e}");
    }
    assert!(Rig::files(&rig.baselines()).is_empty());
}

#[test]
fn an_unreadable_baseline_is_a_failed_comparison() {
    let rig = Rig::new();
    rig.put("p.1.light", b"garbage", Some(&format_sidecar(V1)));
    let m = message(
        rig.store(false, V1)
            .check("p.1.light", &png::encode(&base())),
    );
    assert!(
        m.contains("not a readable PNG") && m.contains(BLESS_COMMAND),
        "{m}"
    );
}

#[test]
fn an_oversized_baseline_is_refused_unread() {
    let rig = Rig::new();
    let path = rig.baselines().join("p.1.light.png");
    let file = fs::File::create(&path).unwrap();
    file.set_len(MAX_PNG_BYTES + 1).unwrap();
    let e = rig
        .store(true, V1)
        .check("p.1.light", &png::encode(&base()))
        .unwrap_err();
    assert!(matches!(e, BaselineError::TooLarge { .. }), "{e}");
}

// ---- bless ----

#[test]
fn bless_writes_a_missing_baseline_png_then_sidecar_and_names_them() {
    let rig = Rig::new();
    let bytes = png::encode(&base());
    let out = rig.store(true, V1).check("p.1.light", &bytes).unwrap();
    let dir = rig.baselines();
    assert_eq!(
        out,
        Outcome::Blessed(vec![
            dir.join("p.1.light.png"),
            dir.join("p.1.light.chrome")
        ])
    );
    assert_eq!(fs::read(dir.join("p.1.light.png")).unwrap(), bytes);
    assert_eq!(
        fs::read_to_string(dir.join("p.1.light.chrome")).unwrap(),
        format_sidecar(V1)
    );
    // No temporary file is left.
    assert_eq!(Rig::files(&dir), ["p.1.light.chrome", "p.1.light.png"]);
    // And the next plain run passes.
    assert_eq!(
        rig.store(false, V1).check("p.1.light", &bytes).unwrap(),
        Outcome::Matched
    );
}

#[test]
fn bless_rewrites_a_failed_baseline_and_its_sidecar() {
    let rig = Rig::new();
    rig.put(
        "p.1.light",
        &png::encode(&base()),
        Some(&format_sidecar(V1)),
    );
    let new = png::encode(&with_pixel(&base(), 3, 3, [0, 0, 0, 255]));
    let out = rig.store(true, V2).check("p.1.light", &new).unwrap();
    assert!(
        matches!(out, Outcome::Blessed(ref w) if w.len() == 2),
        "{out:?}"
    );
    assert_eq!(
        fs::read(rig.baselines().join("p.1.light.png")).unwrap(),
        new
    );
    assert_eq!(
        fs::read_to_string(rig.baselines().join("p.1.light.chrome")).unwrap(),
        format_sidecar(V2)
    );
    assert!(!rig.diffs().exists(), "a bless writes no diff");
}

#[test]
fn bless_leaves_a_baseline_inside_the_tolerance_alone() {
    let rig = Rig::new();
    let old = png::encode(&base());
    rig.put("p.1.light", &old, Some(&format_sidecar(V1)));
    let near = png::encode(&with_pixel(&base(), 2, 2, [202, 198, 200, 253]));
    let out = rig.store(true, V2).check("p.1.light", &near).unwrap();
    assert_eq!(out, Outcome::Matched);
    assert_eq!(
        fs::read(rig.baselines().join("p.1.light.png")).unwrap(),
        old
    );
    assert_eq!(
        fs::read_to_string(rig.baselines().join("p.1.light.chrome")).unwrap(),
        format_sidecar(V1),
        "the sidecar still names the Chrome that wrote the PNG"
    );
}

#[test]
fn bless_writes_only_the_sidecar_next_to_a_matching_png() {
    let rig = Rig::new();
    let old = png::encode(&base());
    rig.put("p.1.light", &old, None);
    let near = png::encode(&with_pixel(&base(), 2, 2, [202, 198, 200, 253]));
    let out = rig.store(true, V2).check("p.1.light", &near).unwrap();
    assert_eq!(
        out,
        Outcome::Blessed(vec![rig.baselines().join("p.1.light.chrome")])
    );
    assert_eq!(
        fs::read(rig.baselines().join("p.1.light.png")).unwrap(),
        old
    );
}

#[test]
fn bless_writes_the_png_before_the_sidecar() {
    // A sidecar path that cannot be replaced (a non-empty directory) makes the second write fail: the PNG
    // must already be in place then (a crash between the two leaves a new PNG with the old sidecar), and
    // the reverse order would have failed before writing the PNG.
    let rig = Rig::new();
    let sidecar = rig.baselines().join("p.1.light.chrome");
    fs::create_dir(&sidecar).unwrap();
    fs::write(sidecar.join("keep"), b"x").unwrap();
    let bytes = png::encode(&base());
    let e = rig.store(true, V1).check("p.1.light", &bytes).unwrap_err();
    assert!(matches!(e, BaselineError::Io { .. }), "{e}");
    assert_eq!(
        fs::read(rig.baselines().join("p.1.light.png")).unwrap(),
        bytes
    );
}

#[test]
fn bless_deletes_orphans_also_when_it_only_writes_a_sidecar() {
    let rig = Rig::new();
    rig.put("p.1.light", &png::encode(&base()), None);
    fs::write(
        rig.baselines().join("old.1.light.chrome"),
        format_sidecar(V1),
    )
    .unwrap();
    let out = rig
        .store(true, V1)
        .check("p.1.light", &png::encode(&base()))
        .unwrap();
    let Outcome::Blessed(written) = out else {
        panic!()
    };
    assert!(written.contains(&rig.baselines().join("old.1.light.chrome")));
    assert_eq!(
        Rig::files(&rig.baselines()),
        ["p.1.light.chrome", "p.1.light.png"]
    );
}

#[test]
fn bless_deletes_a_sidecar_whose_png_is_gone() {
    let rig = Rig::new();
    fs::write(
        rig.baselines().join("old.1.light.chrome"),
        format_sidecar(V1),
    )
    .unwrap();
    fs::write(
        rig.baselines().join("keep.1.light.png"),
        png::encode(&base()),
    )
    .unwrap();
    fs::write(
        rig.baselines().join("keep.1.light.chrome"),
        format_sidecar(V1),
    )
    .unwrap();
    let out = rig
        .store(true, V1)
        .check("p.1.light", &png::encode(&base()))
        .unwrap();
    let Outcome::Blessed(written) = out else {
        panic!()
    };
    assert!(written.contains(&rig.baselines().join("old.1.light.chrome")));
    assert_eq!(
        Rig::files(&rig.baselines()),
        [
            "keep.1.light.chrome",
            "keep.1.light.png",
            "p.1.light.chrome",
            "p.1.light.png"
        ]
    );
}

#[test]
fn a_plain_run_never_writes_into_the_baselines_directory() {
    let rig = Rig::new();
    rig.put("p.1.light", &png::encode(&base()), None);
    fs::write(rig.baselines().join("orphan.chrome"), format_sidecar(V1)).unwrap();
    let before = Rig::files(&rig.baselines());
    for shot in [
        png::encode(&base()),
        png::encode(&with_pixel(&base(), 0, 0, [0, 0, 0, 255])),
    ] {
        rig.store(false, V1).check("p.1.light", &shot).unwrap_err();
        rig.store(false, V1)
            .check("new.1.light", &shot)
            .unwrap_err();
    }
    assert_eq!(Rig::files(&rig.baselines()), before);
}

// ---- the audit ----

fn audit_rig(files: &[&str], used: &[&str]) -> Result<(), String> {
    let rig = Rig::new();
    for f in files {
        fs::write(rig.baselines().join(f), b"x").unwrap();
    }
    let used: Vec<String> = used.iter().map(|s| (*s).to_owned()).collect();
    audit(&rig.baselines(), &used).map_err(|e| e.to_string())
}

#[test]
fn the_audit_fails_on_every_kind_of_stale_or_missing_file() {
    assert_eq!(audit_rig(&["a.png", "a.chrome"], &["a"]), Ok(()));
    assert_eq!(audit_rig(&[], &[]), Ok(()));
    let cases: [(&[&str], &[&str], &str); 8] = [
        (
            &["a.png", "a.chrome", "b.png", "b.chrome"],
            &["a"],
            "b.png is used by no test",
        ),
        (
            &["a.png", "a.chrome", "b.chrome"],
            &["a"],
            "b.chrome has no b.png",
        ),
        (&["a.png"], &["a"], "a.png has no a.chrome"),
        (
            &["a.png", "a.chrome"],
            &["a", "z"],
            "z.png is named by a test and does not exist",
        ),
        (
            &["a.png", "a.chrome", "notes.txt"],
            &["a"],
            "notes.txt is not a baseline or a sidecar",
        ),
        (
            &["a.png", "a.chrome", "a.png.bak"],
            &["a"],
            "a.png.bak is not a baseline or a sidecar",
        ),
        (
            &["a.png", "a.chrome", ".a.png.tmp-1"],
            &["a"],
            ".a.png.tmp-1 is not a baseline or a sidecar",
        ),
        (
            &["a.png", "a.chrome", ".png"],
            &["a"],
            ".png is used by no test",
        ),
    ];
    for (files, used, expected) in cases {
        let m = audit_rig(files, used).unwrap_err();
        assert!(m.contains(expected), "{files:?}: {m}");
    }
}

#[test]
fn the_audit_of_a_missing_directory_is_an_io_error_naming_it() {
    let rig = Rig::new();
    let missing = rig.baselines().join("nope");
    let e = audit(&missing, &[]).unwrap_err();
    assert!(
        matches!(
            e,
            BaselineError::Io {
                what: "listing",
                ..
            }
        ),
        "{e}"
    );
    assert!(e.to_string().contains("nope"), "{e}");
}

#[test]
fn the_audit_fails_on_a_directory_where_a_file_belongs() {
    let rig = Rig::new();
    fs::create_dir(rig.baselines().join("a.png")).unwrap();
    let m = audit(&rig.baselines(), &[]).unwrap_err().to_string();
    assert!(m.contains("a.png is not a baseline or a sidecar"), "{m}");
}

/// The committed set is exactly the matrix of every page named in [`BASELINE_PAGES`], each with a sidecar,
/// each a readable PNG of the matrix width and 800 high, each sidecar a one-line Chrome version.
#[test]
fn the_committed_baselines_are_exactly_the_ones_the_tests_use() {
    audit(&baselines_dir(), &used_names()).unwrap();
    for page in BASELINE_PAGES {
        for width in MATRIX_WIDTHS {
            for theme in MATRIX_THEMES {
                let name = baseline_name(page, width, theme);
                let bytes = fs::read(baselines_dir().join(format!("{name}.png"))).unwrap();
                let image = png::decode(&bytes).unwrap();
                assert_eq!((image.width(), image.height()), (width, 800), "{name}");
                let sidecar = fs::read(baselines_dir().join(format!("{name}.chrome"))).unwrap();
                assert!(
                    parse_sidecar(&sidecar).unwrap().contains("Chrome"),
                    "{name}"
                );
            }
        }
    }
}

// ---- #472 round 2: hostile files, oversized sidecars, the version that cannot be written ----

fn mkfifo(path: &Path) {
    rustix::fs::mknodat(
        rustix::fs::CWD,
        path,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        0,
    )
    .unwrap();
}

/// A sidecar of 257 bytes is `SidecarInvalid { TooLong }` (not `TooLarge`), names the command, and a bless
/// repairs it; 256 bytes is still read. Killed mutants: the `TooLarge` arm of `sidecar` removed (the variant
/// would be `TooLarge`), and `>` turned into `>=` in `read_bounded` (the 256-byte case fails).
#[test]
fn a_257_byte_sidecar_is_an_invalid_sidecar_and_a_bless_repairs_it() {
    let rig = Rig::new();
    let bytes = png::encode(&base());
    for (len, ok) in [(256_usize, true), (257, false)] {
        let line = format!("{}\n", "v".repeat(len - 1));
        rig.put("p.1.light", &bytes, Some(&line));
        let plain = rig.store(false, V1).check("p.1.light", &bytes);
        if ok {
            assert_eq!(plain.unwrap(), Outcome::Matched, "{len}");
        } else {
            let e = plain.unwrap_err();
            assert!(
                matches!(
                    e,
                    BaselineError::SidecarInvalid {
                        problem: SidecarProblem::TooLong,
                        ..
                    }
                ),
                "{e:?}"
            );
            assert!(e.to_string().contains(BLESS_COMMAND), "{e}");
            let r = rig.store(true, V1).check("p.1.light", &bytes).unwrap();
            assert!(matches!(r, Outcome::Blessed(_)));
            assert_eq!(
                fs::read_to_string(rig.baselines().join("p.1.light.chrome")).unwrap(),
                format_sidecar(V1)
            );
        }
    }
}

/// A Chrome version that would write an unreadable sidecar is refused before any file is touched.
#[test]
fn a_chrome_version_that_cannot_be_a_sidecar_blesses_nothing() {
    let long = "x".repeat(300);
    for version in [long.as_str(), "", "two\nlines", "bell\u{7}"] {
        let rig = Rig::new();
        let bytes = png::encode(&base());
        let e = rig
            .store(true, version)
            .check("p.1.light", &bytes)
            .unwrap_err();
        assert!(matches!(e, BaselineError::SidecarInvalid { .. }), "{e:?}");
        assert_eq!(Rig::files(&rig.baselines()), Vec::<String>::new());
    }
}

/// A FIFO where a baseline or a sidecar belongs is `NotRegular`, at once (killed mutant: the regular-file
/// check removed, which makes the read of a FIFO with a writer return empty bytes and fail elsewhere; and the
/// `O_NONBLOCK` removed, which hangs this test's open).
#[test]
fn a_fifo_is_not_a_regular_file() {
    let rig = Rig::new();
    let bytes = png::encode(&base());
    mkfifo(&rig.baselines().join("p.1.light.png"));
    let e = rig.store(false, V1).check("p.1.light", &bytes).unwrap_err();
    assert!(matches!(e, BaselineError::NotRegular { .. }), "{e:?}");
    assert!(e.to_string().contains("not a regular file"), "{e}");

    fs::remove_file(rig.baselines().join("p.1.light.png")).unwrap();
    rig.put("p.1.light", &bytes, None);
    mkfifo(&rig.baselines().join("p.1.light.chrome"));
    let e = rig.store(false, V1).check("p.1.light", &bytes).unwrap_err();
    assert!(matches!(e, BaselineError::NotRegular { .. }), "{e:?}");
}

/// A symlink at the temporary name is unlinked, never written through, and the write then succeeds; a
/// directory at that name is an error and the target of nothing. Killed mutants: `create_new` replaced by
/// `create + truncate` (the victim changes), the unlink-and-retry removed (the write fails).
#[test]
fn a_planted_temporary_name_is_replaced_not_followed() {
    let rig = Rig::new();
    let victim = rig.dir.path().join("victim");
    fs::write(&victim, b"precious").unwrap();
    let target = rig.baselines().join("f.png");
    let tmp = rig
        .baselines()
        .join(format!(".f.png.tmp-{}", std::process::id()));
    std::os::unix::fs::symlink(&victim, &tmp).unwrap();
    write_atomic(&target, b"new").unwrap();
    assert_eq!(fs::read(&victim).unwrap(), b"precious");
    assert_eq!(fs::read(&target).unwrap(), b"new");
    assert!(!tmp.exists() && tmp.symlink_metadata().is_err());

    // A stale regular temporary file of a crashed run is replaced too.
    fs::write(&tmp, b"stale").unwrap();
    write_atomic(&target, b"newer").unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"newer");

    // A directory at the name cannot be unlinked as a file: an error, and nothing is written elsewhere.
    fs::create_dir(&tmp).unwrap();
    let e = write_atomic(&target, b"third").unwrap_err();
    assert!(matches!(e, BaselineError::Io { .. }), "{e:?}");
    assert_eq!(fs::read(&target).unwrap(), b"newer");
}

/// A failure while reporting the diff is named in the message of the unreadable-baseline failure, and a bless
/// writes no failure picture at all.
#[test]
fn an_unreadable_baseline_reports_its_picture_and_a_bless_writes_none() {
    let rig = Rig::new();
    let bytes = png::encode(&base());
    rig.put("p.1.light", b"garbage", Some(&format_sidecar(V1)));
    let m = message(rig.store(false, V1).check("p.1.light", &bytes));
    assert!(m.contains("p.1.light.actual.png"), "{m}");
    assert!(rig.diffs().join("p.1.light.actual.png").is_file());
    fs::remove_dir_all(rig.diffs()).unwrap();
    let r = rig.store(true, V1).check("p.1.light", &bytes).unwrap();
    assert!(matches!(r, Outcome::Blessed(_)));
    assert!(!rig.diffs().exists(), "a bless wrote a failure picture");

    // A diff directory that cannot be created is said, not swallowed.
    let rig = Rig::new();
    rig.put("p.1.light", b"garbage", Some(&format_sidecar(V1)));
    fs::write(rig.diffs(), b"a file where the directory belongs").unwrap();
    let m = message(rig.store(false, V1).check("p.1.light", &bytes));
    assert!(m.contains("could not be written"), "{m}");
}

/// `Several` prints each failure on its own line, in order.
#[test]
fn several_failures_are_one_error_with_every_message() {
    let e = BaselineError::Several {
        errors: vec![
            BaselineError::Missing {
                name: "a.1.light".into(),
            },
            BaselineError::Missing {
                name: "b.1.dark".into(),
            },
        ],
    };
    let text = e.to_string();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert!(
        lines[0].contains("a.1.light") && lines[1].contains("b.1.dark"),
        "{text}"
    );
}
