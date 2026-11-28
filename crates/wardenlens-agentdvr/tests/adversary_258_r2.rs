//! Adversary round 2 for #258: the XML 1.0 `Char` rule on every attribute, not only the camera
//! name, through the public `parse` only.

use wardenlens_agentdvr::{ImportError, parse};

fn malformed(r: &Result<wardenlens_agentdvr::Import, ImportError>) -> bool {
    matches!(r, Err(ImportError::Malformed { .. }))
}

const CAM: &str = "<camera id=\"1\" name=\"Cam\"><settings><videosourcestring>rtsp://192.0.2.1/x</videosourcestring></settings></camera>";

/// A forbidden character in any attribute value, anywhere in the document, raw or as a
/// reference, is malformed: XML 1.0 has no per-attribute exemption.
#[test]
fn a_non_char_in_any_attribute_value_is_malformed() {
    for bad in [
        "\u{FFFE}", "\u{FFFF}", "&#xFFFE;", "&#65535;", "&#x1;", "\u{B}",
    ] {
        let docs = [
            format!("<objects v=\"{bad}\"><cameras>{CAM}</cameras></objects>"),
            format!("<objects><cameras v=\"{bad}\">{CAM}</cameras></objects>"),
            format!("<objects><other a=\"{bad}\"/><cameras>{CAM}</cameras></objects>"),
            format!(
                "<objects><cameras><camera id=\"1\" name=\"Cam\" x=\"{bad}\"><settings><videosourcestring>rtsp://192.0.2.1/x</videosourcestring></settings></camera></cameras></objects>"
            ),
            format!(
                "<objects><cameras><camera id=\"{bad}\" name=\"Cam\"><settings><videosourcestring>rtsp://192.0.2.1/x</videosourcestring></settings></camera></cameras></objects>"
            ),
            format!(
                "<objects><cameras><camera id=\"1\" name=\"Cam\" deleted=\"true{bad}\"><settings><videosourcestring>rtsp://192.0.2.1/x</videosourcestring></settings></camera></cameras></objects>"
            ),
            format!(
                "<objects><cameras><camera id=\"1\" name=\"Cam\"><settings s=\"{bad}\"><videosourcestring>rtsp://192.0.2.1/x</videosourcestring></settings></camera></cameras></objects>"
            ),
            format!(
                "<objects><cameras><camera id=\"1\" name=\"Cam\"><settings><videosourcestring q=\"{bad}\">rtsp://192.0.2.1/x</videosourcestring></settings></camera></cameras></objects>"
            ),
        ];
        for d in docs {
            let r = parse(d.as_bytes());
            assert!(malformed(&r), "{d:?}: {r:?}");
        }
    }
}

/// A U+FFFE name in a deleted camera, or in a later camera after valid ones, still makes the
/// document malformed: the check is not skipped for entries the import would drop anyway.
#[test]
fn a_fffe_name_is_malformed_even_on_a_deleted_or_later_camera() {
    let deleted = "<objects><cameras><camera id=\"1\" name=\"a\u{FFFE}\" deleted=\"true\"><settings><videosourcestring>rtsp://192.0.2.1/x</videosourcestring></settings></camera></cameras></objects>";
    assert!(malformed(&parse(deleted.as_bytes())));
    let later = format!(
        "<objects><cameras>{CAM}<camera id=\"2\" name=\"&#xFFFF;\"><settings><videosourcestring>rtsp://192.0.2.1/y</videosourcestring></settings></camera></cameras></objects>"
    );
    assert!(malformed(&parse(later.as_bytes())));
}

/// The neighbours of the forbidden pair parse: U+FFFD (the last allowed BMP character) and
/// U+10000 (the first supplementary) as raw characters and references in a name.
#[test]
fn the_neighbours_of_fffe_and_ffff_are_not_malformed() {
    for ok in [
        "\u{FFFD}",
        "&#xFFFD;",
        "\u{10000}",
        "&#x10000;",
        "&#65533;",
        "\u{D7FF}",
        "\u{E000}",
    ] {
        let d = format!(
            "<objects><cameras><camera id=\"1\" name=\"a{ok}b\"><settings><videosourcestring>rtsp://192.0.2.1/x</videosourcestring></settings></camera></cameras></objects>"
        );
        let r = parse(d.as_bytes());
        assert!(!malformed(&r), "{ok:?}: {r:?}");
        let i = r.expect("parses");
        assert_eq!(i.cameras.len() + i.skipped.len(), 1, "{ok:?}");
    }
}
