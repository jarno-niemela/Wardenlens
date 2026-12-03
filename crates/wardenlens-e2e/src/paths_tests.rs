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
        ui_dist(&env(&[("CARGO_TARGET_DIR", "/var/t")])),
        workspace_root().join("target/ui/dist")
    );
}

#[test]
fn relative_ui_dist_is_resolved_against_the_workspace_root_not_the_crate() {
    let p = ui_dist(&env(&[("WARDENLENS_UI_DIST", "dist-x")]));
    assert_eq!(p, workspace_root().join("dist-x"));
    assert_eq!(
        ui_dist(&env(&[("WARDENLENS_UI_DIST", "/abs/dist")])),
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
