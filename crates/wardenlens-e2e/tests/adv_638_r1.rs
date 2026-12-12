//! Adversary round 1 for #638: `paths::ui_dist` under the gate marker. The ticket's claim: with
//! `WARDENLENS_E2E_GATE` present it "refuses any path other than `<workspace>/target/ui/dist`". The comparison is
//! lexical first (`..` resolved by text), so a `..` after a symlink names another directory while it compares equal.
//! No Chrome, no cargo: a symlink in a scratch directory under the workspace's `target/`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use wardenlens_e2e::paths::{ui_dist, workspace_root};

/// A scratch directory under `<root>/target`, removed on drop (also when an assertion fails: a panic unwinds through
/// `Drop`; only a SIGKILL leaves an `adv638-*` entry behind). It cannot be a `tempfile` directory: the path under test
/// must be `<workspace root>/target/<link>/../ui/dist`, so the link has to live in the real `target/`, and
/// `ui_dist` anchors on the workspace root with no way to give it another one.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn gate_env(dist: &Path) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("WARDENLENS_E2E_GATE".to_owned(), "1".to_owned()),
        ("WARDENLENS_UI_DIST".to_owned(), dist.display().to_string()),
    ])
}

/// `<root>/target/<link>/../ui/dist` where `<link>` is a symlink to `<stale>/deep`: the kernel resolves the `..`
/// AFTER following the link, so the path opens `<stale>/ui/dist` (a stale bundle), yet it is lexically
/// `<root>/target/ui/dist`. The marker is present, so it must be refused (or the returned path must at least be the
/// directory gate-ui built).
#[test]
fn a_dotdot_after_a_symlink_cannot_point_the_gate_run_at_another_bundle() {
    let root = workspace_root();
    let target = root.join("target");
    std::fs::create_dir_all(&target).unwrap();
    let pid = std::process::id();
    let stale = Scratch(target.join(format!("adv638-stale-{pid}")));
    let link = Scratch(target.join(format!("adv638-link-{pid}")));
    std::fs::create_dir_all(stale.0.join("deep")).unwrap();
    std::fs::create_dir_all(stale.0.join("ui/dist")).unwrap();
    std::fs::write(stale.0.join("ui/dist/STALE"), b"stale bundle").unwrap();
    std::os::unix::fs::symlink(stale.0.join("deep"), &link.0).unwrap();

    let asked = link.0.join("../ui/dist");
    // The precondition: the path really opens the stale bundle.
    assert!(
        asked.join("STALE").is_file(),
        "precondition: {asked:?} resolves into the stale bundle"
    );
    match ui_dist(&gate_env(&asked)) {
        Err(_) => {}
        Ok(p) => assert!(
            !p.join("STALE").exists(),
            "ui_dist accepted {p:?} under WARDENLENS_E2E_GATE, which opens the stale bundle {:?}, not {:?}",
            stale.0.join("ui/dist"),
            root.join("target/ui/dist")
        ),
    }
}

/// Control (passes): the plain spellings of the built bundle are accepted, a sibling is refused.
#[test]
fn the_built_bundle_by_its_plain_spellings_is_accepted_and_a_sibling_refused() {
    let root = workspace_root();
    for ok in [
        root.join("target/ui/dist"),
        root.join("target/ui/dist/"),
        root.join("target/./ui/dist"),
        root.join("target/ui/x/../dist"),
    ] {
        assert!(ui_dist(&gate_env(&ok)).is_ok(), "{ok:?} refused");
    }
    assert!(ui_dist(&gate_env(Path::new("target/ui/dist"))).is_ok());
    for bad in [
        root.join("target/ui/dist2"),
        root.join("target/ui"),
        root.clone(),
        PathBuf::from("/"),
        PathBuf::new(),
        root.join("target/ui/dist/.."),
    ] {
        assert!(ui_dist(&gate_env(&bad)).is_err(), "{bad:?} accepted");
    }
}
