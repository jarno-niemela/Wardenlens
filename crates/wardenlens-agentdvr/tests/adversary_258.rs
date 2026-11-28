//! Adversary round 1 for #258: the XML 1.0 `Char` boundary in attribute values and element
//! text, through the public `parse` only, with an oracle written from the XML 1.0 spec
//! (production [2]) rather than the parser's own predicate.

use std::fmt::Write as _;

use proptest::prelude::*;
use wardenlens_agentdvr::{ImportError, parse, parse_json};

/// XML 1.0 production [2], written independently of the crate.
fn spec_char(n: u32) -> bool {
    n == 0x9
        || n == 0xA
        || n == 0xD
        || (0x20..=0xD7FF).contains(&n)
        || (0xE000..=0xFFFD).contains(&n)
        || (0x1_0000..=0x10_FFFF).contains(&n)
}

fn camera_doc(name_attr: &str, settings: &str) -> String {
    format!(
        "<objects><cameras><camera id=\"1\" name=\"{name_attr}\"><settings>\
         <videosourcestring>rtsp://192.0.2.1/x</videosourcestring>{settings}</settings>\
         </camera></cameras></objects>"
    )
}

fn malformed(r: &Result<wardenlens_agentdvr::Import, ImportError>) -> bool {
    matches!(r, Err(ImportError::Malformed { .. }))
}

/// Every boundary of production [2], plus every C0 control, as a raw character and as a
/// character reference, in a camera name: refused as malformed exactly when it is not a Char.
#[test]
fn name_attribute_follows_the_xml_char_production_at_every_boundary() {
    let mut points: Vec<u32> = (0x0..=0x20).collect();
    points.extend([
        0x7F, 0x80, 0x9F, 0xD7FF, 0xE000, 0xFDCF, 0xFDD0, 0xFDEF, 0xFDF0, 0xFFFC, 0xFFFD, 0xFFFE,
        0xFFFF, 0x1_0000, 0x1_FFFE, 0x1_FFFF, 0x10_FFFD, 0x10_FFFE, 0x10_FFFF,
    ]);
    for n in points {
        let Some(c) = char::from_u32(n) else { continue };
        let want_malformed = !spec_char(n);
        // A raw `"`, `&` or `<` breaks the attribute for reasons that are not about Char.
        if !matches!(c, '"' | '&' | '<') {
            let raw = camera_doc(&format!("a{c}b"), "");
            let r = parse(raw.as_bytes());
            assert_eq!(malformed(&r), want_malformed, "raw U+{n:04X}: {r:?}");
        }
        for form in [format!("&#x{n:X};"), format!("&#{n};")] {
            let d = camera_doc(&format!("a{form}b"), "");
            let r = parse(d.as_bytes());
            assert_eq!(malformed(&r), want_malformed, "ref {form}: {r:?}");
        }
    }
}

/// The same boundaries as character references in element text: a reference to a non-Char is
/// malformed in every field, a reference to a Char is not.
#[test]
fn character_references_in_element_text_follow_the_xml_char_production() {
    let points = [
        0x0_u32, 0x1, 0x8, 0x9, 0xA, 0xB, 0xC, 0xD, 0x1F, 0x20, 0xD7FF, 0xE000, 0xFDD0, 0xFFFD,
        0xFFFE, 0xFFFF, 0x1_0000, 0x1_FFFE, 0x10_FFFF,
    ];
    for n in points {
        for field in ["login", "password"] {
            let d = camera_doc("Cam", &format!("<{field}>u&#x{n:X};v</{field}>"));
            let r = parse(d.as_bytes());
            assert_eq!(malformed(&r), !spec_char(n), "{field} &#x{n:X};: {r:?}");
        }
    }
}

/// A non-Char anywhere in a stored text field never reaches a credential: a raw C0 control in
/// the login or password field is skipped (lenient read, strict validation), never emitted.
#[test]
fn a_raw_c0_control_in_a_login_field_is_never_emitted() {
    for n in (0x1_u32..0x20).chain([0x7F]) {
        let Some(c) = char::from_u32(n) else { continue };
        for (login, password) in [
            (format!("u{c}v"), "p".to_owned()),
            ("u".to_owned(), format!("p{c}q")),
        ] {
            let d = camera_doc(
                "Cam",
                &format!("<login>{login}</login><password>{password}</password>"),
            );
            match parse(d.as_bytes()) {
                Ok(i) => {
                    for cam in &i.cameras {
                        assert!(cam.credential.is_none(), "U+{n:04X} emitted a credential");
                    }
                }
                Err(e) => assert!(
                    matches!(e, ImportError::Malformed { .. }),
                    "U+{n:04X}: {e:?}"
                ),
            }
        }
    }
}

/// XML and JSON share `assemble`; a name both formats can carry must give the same verdict.
/// For U+FFFE the XML document is malformed (Char), so there is nothing to compare; for the
/// other noncharacters both must agree on imported versus skipped.
#[test]
fn json_and_xml_agree_on_noncharacter_names_xml_allows() {
    let mut nonchars: Vec<u32> = (0xFDD0..=0xFDEF).collect();
    for plane in 1_u32..=16 {
        nonchars.push(plane * 0x1_0000 + 0xFFFE);
        nonchars.push(plane * 0x1_0000 + 0xFFFF);
    }
    for n in nonchars {
        let Some(c) = char::from_u32(n) else { continue };
        let name = format!("a{c}b");
        let x = parse(camera_doc(&name, "").as_bytes()).expect("xml");
        let json = format!(
            "{{\"cameras\":[{{\"id\":1,\"name\":\"{name}\",\"settings\":{{\"videosourcestring\":\"rtsp://192.0.2.1/x\"}}}}]}}"
        );
        let j = parse_json(json.as_bytes()).expect("json");
        assert_eq!(x.cameras.len(), j.cameras.len(), "U+{n:04X}");
        assert_eq!(x.skipped.len(), j.skipped.len(), "U+{n:04X}");
    }
}

/// The #258 criterion at 10k cases with an independent oracle and a generator that reaches
/// U+FFFE and U+FFFF often (the regex class in the crate's proptest reaches them rarely).
fn hostile_char() -> impl Strategy<Value = char> {
    prop_oneof![
        3 => any::<char>(),
        1 => prop::sample::select(vec!['\u{FFFE}', '\u{FFFF}', '\u{FDD0}', '\u{FDEF}', '\u{1FFFE}', '\u{10FFFF}', '\u{FFFD}', '\u{E000}', '\u{D7FF}', '\t', '\n', '\r', '&', '<', '"']),
    ]
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(10_000))]

    #[test]
    fn hostile_names_are_malformed_exactly_when_not_xml_chars(
        names in prop::collection::vec(prop::collection::vec(hostile_char(), 0..12), 1..5)
    ) {
        let names: Vec<String> = names.into_iter().map(|v| v.into_iter().collect()).collect();
        let mut body = String::new();
        for (i, n) in names.iter().enumerate() {
            let _ = write!(
                body,
                "<camera id=\"{i}\" name=\"{}\"><settings><videosourcestring>rtsp://192.0.2.1/x{i}</videosourcestring></settings></camera>",
                esc(n)
            );
        }
        let d = format!("<objects><cameras>{body}</cameras></objects>");
        let r = parse(d.as_bytes());
        let all_chars = names.iter().all(|n| n.chars().all(|c| spec_char(u32::from(c))));
        if all_chars {
            match &r {
                Ok(i) => prop_assert_eq!(i.cameras.len().checked_add(i.skipped.len()), Some(names.len())),
                Err(e) => prop_assert!(matches!(e, ImportError::DuplicateName { .. }), "{e:?}"),
            }
        } else {
            prop_assert!(malformed(&r), "{r:?}");
        }
    }
}
