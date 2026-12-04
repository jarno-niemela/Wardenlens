//! Unit tests of `fonts`: the committed files are pinned by sha256, and the generated fontconfig names the
//! bundled directory and nothing else. That Chrome really renders with them and with no system font is
//! measured in a browser (`tests/determinism_fonts.rs`).

use super::*;
use sha2::{Digest as _, Sha256};

/// The sha256 of each committed font file (the same values are in `fonts/README`). A changed, replaced or
/// truncated font fails here, not as a screenshot difference.
const PINNED: [(&str, &str); 4] = [
    (
        "LiberationSans-Regular.ttf",
        "075e71be4c58beda172ecb574a799308f04c3d054c6a5b7434954d3b0f1b28d8",
    ),
    (
        "LiberationSans-Bold.ttf",
        "b72c65e551d653b54217ffad0d1454ce0657e4e8d4a28bcc79e0acd2598f4bf3",
    ),
    (
        "LiberationMono-Regular.ttf",
        "d18235f1e874771f4eaec3ddd6ddb4db849d334bdc6930c5c2185d9344834e62",
    ),
    (
        "LiberationMono-Bold.ttf",
        "50464e64aaadea741fb9516748aee296d570439406be11d63df22294e77ba867",
    ),
];

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

#[test]
fn every_committed_font_file_has_its_pinned_sha256() {
    for (name, sha) in PINNED {
        let bytes = std::fs::read(font_dir().join(name)).unwrap();
        assert_eq!(hex(&Sha256::digest(&bytes)), sha, "{name}");
    }
}

#[test]
fn the_pinned_list_is_the_font_list() {
    let pinned: Vec<&str> = PINNED.iter().map(|(n, _)| *n).collect();
    assert_eq!(pinned, FONT_FILES);
}

/// Only the four faces are bundled, with the licence and the README beside them: no Narrow (GPL-2 in the
/// host package), no italics, no Serif.
#[test]
fn the_font_directory_holds_exactly_the_four_faces_the_licence_and_the_readme() {
    let mut names: Vec<String> = std::fs::read_dir(font_dir())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let mut want: Vec<String> = FONT_FILES.iter().map(|s| (*s).to_owned()).collect();
    want.extend(["LICENSE".to_owned(), "README".to_owned()]);
    want.sort();
    assert_eq!(names, want);
}

#[test]
fn the_licence_is_the_ofl_1_1_with_the_liberation_notice() {
    let text = std::fs::read_to_string(font_dir().join("LICENSE")).unwrap();
    for needle in [
        "Reserved Font Name Liberation",
        "SIL OPEN FONT LICENSE Version 1.1 - 26 February 2007",
        "PERMISSION & CONDITIONS",
        "DISCLAIMER",
    ] {
        assert!(text.contains(needle), "{needle}");
    }
}

#[test]
fn the_readme_lists_every_pin() {
    let text = std::fs::read_to_string(font_dir().join("README")).unwrap();
    for (name, sha) in PINNED {
        assert!(text.contains(&format!("{sha}  {name}")), "{name}");
    }
    assert!(text.contains("2.1.5"));
}

#[test]
fn the_fontconfig_names_one_font_directory_one_cache_and_no_include() {
    let conf = fonts_conf("/crate/fonts", "/browser/tmp/fontconfig");
    assert_eq!(conf.matches("<dir").count(), 1, "{conf}");
    assert!(conf.contains("<dir>/crate/fonts</dir>"));
    assert_eq!(conf.matches("<cachedir").count(), 1);
    assert!(conf.contains("<cachedir>/browser/tmp/fontconfig</cachedir>"));
    // No system directory, no system configuration, no other cache.
    for forbidden in [
        "<include",
        "conf.d",
        "/usr/",
        "/etc/",
        "/home/",
        "~",
        "<cachedir prefix",
    ] {
        assert!(!conf.contains(forbidden), "{forbidden} in {conf}");
    }
}

#[test]
fn the_fontconfig_aliases_the_generic_families_and_appends_the_fallback_to_every_pattern() {
    let conf = fonts_conf("/f", "/c");
    assert!(
        conf.contains(
            "<family>sans-serif</family><prefer><family>Liberation Sans</family></prefer>"
        )
    );
    assert!(
        conf.contains("<family>serif</family><prefer><family>Liberation Sans</family></prefer>")
    );
    assert!(
        conf.contains(
            "<family>monospace</family><prefer><family>Liberation Mono</family></prefer>"
        )
    );
    assert!(conf.contains(
        "<match target=\"pattern\">\n    <edit name=\"family\" mode=\"append_last\"><string>Liberation Sans</string></edit>"
    ));
}

#[test]
fn a_path_with_markup_characters_cannot_add_configuration() {
    let conf = fonts_conf("/a</dir><include>/etc/fonts</include>&", "/c&d");
    assert!(!conf.contains("<include"), "{conf}");
    assert!(conf.contains("/a&lt;/dir&gt;&lt;include&gt;/etc/fonts&lt;/include&gt;&amp;"));
    assert!(conf.contains("/c&amp;d"));
    assert_eq!(conf.matches("<dir>").count(), 1);
}

#[test]
fn the_font_directory_is_the_crates_own() {
    assert!(font_dir().ends_with("crates/wardenlens-e2e/fonts"));
    assert!(font_dir().is_dir());
}
