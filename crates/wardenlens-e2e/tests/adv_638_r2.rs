//! Adversary round 2 for #638: `paths::ui_dist` under the gate marker with a `..` CHAIN, where the second `..` pops the
//! symlink itself (`<link>/x/../..`). Only the component right before each `..` is checked for a symlink, so the text
//! comparison is used although the kernel opens another directory; the accepted value must still be the built bundle.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use wardenlens_e2e::paths::{ui_dist, workspace_root};

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn gate_env(dist: &Path) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("WARDENLENS_E2E_GATE".to_owned(), String::new()),
        ("WARDENLENS_UI_DIST".to_owned(), dist.display().to_string()),
    ])
}

#[test]
fn a_dotdot_chain_that_pops_a_symlink_never_yields_the_stale_bundle() {
    let root = workspace_root();
    let target = root.join("target");
    std::fs::create_dir_all(&target).unwrap();
    let pid = std::process::id();
    let stale = Scratch(target.join(format!("adv638r2-stale-{pid}")));
    let link = Scratch(target.join(format!("adv638r2-link-{pid}")));
    std::fs::create_dir_all(stale.0.join("a/b/x")).unwrap();
    std::fs::create_dir_all(stale.0.join("a/ui/dist")).unwrap();
    std::fs::write(stale.0.join("a/ui/dist/STALE"), b"stale").unwrap();
    std::os::unix::fs::symlink(stale.0.join("a/b"), &link.0).unwrap();

    // Text: <target>/ui/dist. Kernel: <stale>/a/ui/dist.
    let asked = link.0.join("x/../../ui/dist");
    assert!(asked.join("STALE").is_file(), "precondition: {asked:?}");
    match ui_dist(&gate_env(&asked)) {
        Err(_) => {}
        Ok(p) => {
            assert_eq!(p, root.join("target/ui/dist"));
            assert!(!p.join("STALE").exists());
        }
    }
    // The empty marker value counts as present: a sibling is refused.
    assert!(ui_dist(&gate_env(&target.join("ui/dist2"))).is_err());
    // A missing directory before a `..` cannot be canonicalised; the text decides, and the built path comes back.
    let missing = target.join(format!("adv638r2-missing-{pid}/../ui/dist"));
    if let Ok(p) = ui_dist(&gate_env(&missing)) {
        assert_eq!(p, root.join("target/ui/dist"));
    }
}
