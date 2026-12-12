//! Unit tests of `paths`.

use super::*;

fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[test]
fn root_is_the_directory_holding_the_workspace_manifest() {
    assert!(workspace_root().join("Cargo.toml").is_file());
    assert!(workspace_root().join("crates/wardenlens-e2e").is_dir());
}

#[test]
fn target_defaults_to_the_workspace_target() {
    assert_eq!(target_dir(&env(&[])), workspace_root().join("target"));
}

#[test]
fn absolute_cargo_target_dir_is_used_as_given() {
    assert_eq!(
        target_dir(&env(&[("CARGO_TARGET_DIR", "/var/t")])),
        Path::new("/var/t")
    );
}

#[test]
fn relative_cargo_target_dir_is_anchored_to_the_workspace_root() {
    assert_eq!(
        target_dir(&env(&[("CARGO_TARGET_DIR", "out")])),
        workspace_root().join("out")
    );
}

#[test]
fn ui_dist_ignores_cargo_target_dir() {
    assert_eq!(
        ui_dist(&env(&[("CARGO_TARGET_DIR", "/var/t")])).unwrap(),
        workspace_root().join("target/ui/dist")
    );
}

#[test]
fn relative_ui_dist_is_resolved_against_the_workspace_root_not_the_crate() {
    let p = ui_dist(&env(&[("WARDENLENS_UI_DIST", "dist-x")])).unwrap();
    assert_eq!(p, workspace_root().join("dist-x"));
    assert_eq!(
        ui_dist(&env(&[("WARDENLENS_UI_DIST", "/abs/dist")])).unwrap(),
        Path::new("/abs/dist")
    );
}

#[test]
fn diff_images_go_under_the_target_dir() {
    assert_eq!(
        diff_dir(&env(&[("CARGO_TARGET_DIR", "/var/t")])),
        Path::new("/var/t/e2e")
    );
}

// ---- #638: inside scripts/gate-ui only the bundle it built is accepted ----

const MARKER: &str = "WARDENLENS_E2E_GATE";

/// Every spelling of the built bundle's own path is accepted inside the gate; every other path is refused, the
/// prefix, the parent, the child and the sibling included. Outside the gate (no marker) all of them are accepted.
#[test]
fn inside_the_gate_only_the_built_bundle_is_accepted() {
    let root = tempfile::tempdir().unwrap();
    let r = root.path().display().to_string();
    let ok = [
        ("unset", None),
        ("absolute", Some(format!("{r}/target/ui/dist"))),
        ("trailing slash", Some(format!("{r}/target/ui/dist/"))),
        ("a dot", Some(format!("{r}/target/./ui/dist"))),
        ("a dot-dot", Some(format!("{r}/target/ui/../ui/dist"))),
        ("relative", Some("target/ui/dist".to_owned())),
    ];
    let refused = [
        ("stale absolute", "/stale/dist".to_owned()),
        ("relative elsewhere", "dist-x".to_owned()),
        (
            "a sibling with the same prefix",
            format!("{r}/target/ui/dist2"),
        ),
        ("the parent", format!("{r}/target/ui")),
        ("a child", format!("{r}/target/ui/dist/x")),
        ("another target", format!("{r}/other/ui/dist")),
        (
            "escaping the root",
            format!("{r}/target/../../x/target/ui/dist"),
        ),
        ("empty", String::new()),
    ];
    for marker in ["1", "", "0"] {
        for (name, dist) in &ok {
            let mut pairs = vec![(MARKER, marker)];
            if let Some(d) = dist {
                pairs.push(("WARDENLENS_UI_DIST", d.as_str()));
            }
            let got = ui_dist_under(root.path(), &env(&pairs));
            assert_eq!(
                got.unwrap(),
                root.path().join("target/ui/dist"),
                "{name} / marker {marker:?}"
            );
        }
        for (name, dist) in &refused {
            let e = ui_dist_under(
                root.path(),
                &env(&[(MARKER, marker), ("WARDENLENS_UI_DIST", dist)]),
            )
            .unwrap_err();
            let Error::UiDistInGate { variable, .. } = &e else {
                panic!("{name}: {e:?}");
            };
            assert_eq!(*variable, MARKER, "{name}");
            let text = e.to_string();
            assert!(text.contains(MARKER), "{name}: {text}");
            assert!(text.contains("WARDENLENS_UI_DIST"), "{name}: {text}");
            // Outside the gate the same value is taken as given.
            assert!(
                ui_dist_under(root.path(), &env(&[("WARDENLENS_UI_DIST", dist)])).is_ok(),
                "{name} without the marker"
            );
        }
    }
}

/// A link to the built bundle (a symlinked checkout path) is the same place; a link to anything else is not.
#[test]
fn inside_the_gate_a_symlink_to_the_built_bundle_is_accepted_and_one_to_another_is_not() {
    let root = tempfile::tempdir().unwrap();
    let real = root.path().join("target/ui/dist");
    std::fs::create_dir_all(&real).unwrap();
    let other = root.path().join("stale");
    std::fs::create_dir_all(&other).unwrap();
    let to_real = root.path().join("alias-real");
    let to_other = root.path().join("alias-other");
    std::os::unix::fs::symlink(&real, &to_real).unwrap();
    std::os::unix::fs::symlink(&other, &to_other).unwrap();
    let run = |p: &Path| {
        ui_dist_under(
            root.path(),
            &env(&[
                (MARKER, "1"),
                ("WARDENLENS_UI_DIST", &p.display().to_string()),
            ]),
        )
    };
    // The accepted spelling comes back as the expected path, not as the link.
    assert_eq!(run(&to_real).unwrap(), real);
    assert!(matches!(run(&to_other), Err(Error::UiDistInGate { .. })));
}

/// A `..` after a symlink names what the kernel opens (the link's target's parent), not what the text says (#638
/// round 1, adversary): refused, whether or not the other spelling exists; a `..` after a plain directory is the text.
#[test]
fn inside_the_gate_a_dotdot_after_a_symlink_is_not_resolved_by_text() {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("target");
    let real = target.join("ui/dist");
    std::fs::create_dir_all(&real).unwrap();
    std::fs::create_dir_all(target.join("ui/x")).unwrap();
    // <target>/link -> <stale>/deep, so <target>/link/../ui/dist opens <stale>/ui/dist.
    let stale = root.path().join("stale");
    std::fs::create_dir_all(stale.join("deep")).unwrap();
    std::fs::create_dir_all(stale.join("ui/dist")).unwrap();
    std::os::unix::fs::symlink(stale.join("deep"), target.join("link")).unwrap();
    // <target>/ui/self -> <target>/ui/x: the kernel resolves `self/..` to <target>/ui, the text to the same place.
    std::os::unix::fs::symlink(target.join("ui/x"), target.join("ui/self")).unwrap();
    let run = |p: &Path| {
        ui_dist_under(
            root.path(),
            &env(&[
                (MARKER, "1"),
                ("WARDENLENS_UI_DIST", &p.display().to_string()),
            ]),
        )
    };
    assert!(matches!(
        run(&target.join("link/../ui/dist")),
        Err(Error::UiDistInGate { .. })
    ));
    // A link that does not exist is no link: nothing to open, so the text decides.
    assert_eq!(run(&target.join("nope/../ui/dist")).unwrap(), real);
    // A real directory before the `..` is the text.
    assert_eq!(run(&target.join("ui/x/../dist")).unwrap(), real);
    // The same `..` after a link that really leads there is accepted through the filesystem's own answer.
    assert_eq!(run(&target.join("ui/self/../dist")).unwrap(), real);
}

/// `lexical_checked` is `None` exactly when a component a `..` pops is a symlink, whichever `..` of a chain pops it
/// (#638 round 3: only the component before the first `..` was checked).
#[test]
fn a_dotdot_after_a_symlink_is_not_lexical() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("real")).unwrap();
    std::os::unix::fs::symlink(d.path().join("real"), d.path().join("l")).unwrap();
    assert_eq!(lexical_checked(&d.path().join("l/..")), None);
    assert_eq!(
        lexical_checked(&d.path().join("l/a/..")),
        Some(d.path().join("l"))
    );
    assert_eq!(
        lexical_checked(&d.path().join("real/..")),
        Some(d.path().to_path_buf())
    );
    assert_eq!(
        lexical_checked(&d.path().join("gone/..")),
        Some(d.path().to_path_buf())
    );
    // A chain: the second `..` pops the link itself, however many components came between.
    std::fs::create_dir_all(d.path().join("real/x/y")).unwrap();
    assert_eq!(lexical_checked(&d.path().join("l/x/../..")), None);
    assert_eq!(lexical_checked(&d.path().join("l/x/y/../../..")), None);
    assert_eq!(lexical_checked(&d.path().join("l/./x/../..")), None);
    // A chain popping only real directories is text; one popping a link deeper in the chain is refused too.
    assert_eq!(
        lexical_checked(&d.path().join("real/x/y/../..")),
        Some(d.path().join("real"))
    );
    std::os::unix::fs::symlink(d.path().join("real/x"), d.path().join("real/x/y/m")).unwrap();
    assert_eq!(lexical_checked(&d.path().join("real/x/y/m/../..")), None);
}

/// The message carries the observed path with control characters escaped, and the only accepted path.
#[test]
fn the_refusal_names_the_marker_the_path_and_the_accepted_path() {
    let root = tempfile::tempdir().unwrap();
    let e = ui_dist_under(
        root.path(),
        &env(&[(MARKER, "1"), ("WARDENLENS_UI_DIST", "/stale/\ndist")]),
    )
    .unwrap_err();
    let text = e.to_string();
    assert!(text.contains("WARDENLENS_E2E_GATE"), "{text}");
    assert!(!text.contains('\n'), "{text}");
    assert!(text.contains("/stale/"), "{text}");
    assert!(text.contains("target/ui/dist"), "{text}");
}

/// The text normalisation of `..` does not climb above a root, and a relative path keeps its leading `..`.
#[test]
fn lexical_normalisation_never_escapes_above_the_root() {
    assert_eq!(lexical(Path::new("/a/../../b")), Path::new("/b"));
    assert_eq!(lexical(Path::new("a/../../b")), Path::new("../b"));
    assert_eq!(lexical(Path::new("../x/..")), Path::new(".."));
    assert_eq!(lexical(Path::new("./a/./b")), Path::new("a/b"));
    assert_eq!(lexical(Path::new("/a/./b/../c/")), Path::new("/a/c"));
}
