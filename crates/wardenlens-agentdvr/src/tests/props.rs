//! Property tests: no panic on arbitrary or mutated bytes, round trips of the URL split over
//! generated components (including multibyte ones), and the accounting invariant.

use proptest::prelude::*;
use secrecy::ExposeSecret;

use crate::document::is_xml_char;
use crate::{ImportError, parse};

use super::fixtures::{Cam, doc, one};

const PW: &str = "Pw-S3ntinel-9x";

fn valid_doc() -> Vec<u8> {
    let cams = [
        Cam::new(
            "Caf\u{e9} \u{4e2d} &<",
            "rtsp://user:Pw-S3ntinel-9x@192.0.2.10:8554/s?a=1&b=2",
        ),
        Cam::new("Back", "rtsp://[2001:db8::1]/s").login("user", PW),
        Cam::new("Skip", "http://192.0.2.3/x"),
    ];
    let mut d = doc(&cams);
    d.insert_str(d.find("<objects").unwrap_or(0), "<!-- c --><?pi x?>");
    d.into_bytes()
}

/// The oracle's well-formedness test, using the parser's own predicate, not a copy (SEC-10).
/// Literal characters are checked only in attribute values (the name here); literal characters in
/// element text (source, login, password) are read leniently by design, as the control-character
/// source tests rely on. Character references are checked everywhere.
fn cams_are_xml_text(cams: &[Cam]) -> bool {
    cams.iter()
        .filter_map(|c| c.name.as_ref())
        .all(|s| s.chars().all(is_xml_char))
}

fn assert_no_leak(r: &Result<crate::Import, ImportError>) {
    let shown = format!("{r:?}{r:#?}");
    assert!(!shown.contains("S3ntinel"), "{shown}");
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn arbitrary_bytes_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..4096)) {
        let r = parse(&bytes);
        assert_no_leak(&r);
    }

    #[test]
    fn arbitrary_text_in_xml_clothes_never_panics(s in "[ -~\u{80}-\u{2fff}<>&/=\"'!?\\[\\]-]{0,600}") {
        let r = parse(s.as_bytes());
        assert_no_leak(&r);
        let wrapped = format!("<objects><cameras>{s}</cameras></objects>");
        let r = parse(wrapped.as_bytes());
        assert_no_leak(&r);
    }

    #[test]
    fn mutated_valid_documents_never_panic_or_leak(
        edits in proptest::collection::vec((any::<usize>(), 0u8..4, any::<u8>(), 0usize..40), 1..6)
    ) {
        let mut b = valid_doc();
        for (at, kind, byte, len) in edits {
            if b.is_empty() { break; }
            let at = at % b.len();
            match kind {
                0 => b[at] = byte,
                1 => { let end = (at + len).min(b.len()); b.drain(at..end); }
                2 => { let chunk: Vec<u8> = b[at..(at + len).min(b.len())].to_vec(); for (i, c) in chunk.into_iter().enumerate() { b.insert(at + i, c); } }
                _ => { b.insert(at, byte); }
            }
        }
        let r = parse(&b);
        assert_no_leak(&r);
    }

    #[test]
    fn truncations_and_splices_never_panic(cut in 0usize..2000, other in 0usize..2000) {
        let b = valid_doc();
        let cut = cut % (b.len() + 1);
        let other = other % (b.len() + 1);
        let mut spliced = b[..cut].to_vec();
        spliced.extend_from_slice(&b[other..]);
        assert_no_leak(&parse(&b[..cut]));
        assert_no_leak(&parse(&spliced));
    }

    /// Well-formed documents with hostile components: arbitrary names, sources and logins
    /// (multibyte included), never a panic, every camera accounted for, ids unique.
    #[test]
    fn hostile_components_in_a_well_formed_document(
        cams in proptest::collection::vec(
            (
                proptest::option::of("[^\u{0}-\u{8}\u{b}\u{c}\u{e}-\u{1f}]{0,40}"),
                proptest::option::of("[^\u{0}-\u{8}\u{b}\u{c}\u{e}-\u{1f}]{0,80}"),
                proptest::option::of("[^\u{0}-\u{8}\u{b}\u{c}\u{e}-\u{1f}]{0,20}"),
                proptest::option::of("[^\u{0}-\u{8}\u{b}\u{c}\u{e}-\u{1f}]{0,20}"),
            ),
            0..8,
        )
    ) {
        let cams: Vec<Cam> = cams.into_iter().map(|(name, source, login, password)| {
            let mut c = Cam::new("x", "x");
            c.name = name;
            c.source = source;
            c.login = login.map(|l| format!("{l}{PW}"));
            c.password = password.map(|p| format!("{p}{PW}"));
            c
        }).collect();
        let n = cams.len();
        let r = parse(doc(&cams).as_bytes());
        assert_no_leak(&r);
        if !cams_are_xml_text(&cams) {
            // A name with a character XML 1.0 forbids (U+FFFE, U+FFFF; the shared
            // `is_xml_char`) makes the document malformed, however it is escaped.
            prop_assert!(matches!(r, Err(ImportError::Malformed { .. })), "{r:?}");
            return Ok(());
        }
        match r {
            Ok(i) => {
                prop_assert_eq!(i.cameras.len() + i.skipped.len(), n);
                let ids: std::collections::BTreeSet<_> = i.cameras.iter().map(|c| c.id.as_str()).collect();
                prop_assert_eq!(ids.len(), i.cameras.len());
                for c in &i.cameras {
                    prop_assert!(c.id.as_str().len() <= 32);
                }
            }
            Err(e) => {
                let ok = matches!(e, ImportError::DuplicateName { .. });
                prop_assert!(ok);
            }
        }
    }
}

fn pct_all(s: &str) -> String {
    s.bytes().fold(String::new(), |mut acc, b| {
        acc.push_str(&format!("%{b:02X}"));
        acc
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Host, port, path and credential written into a URL come back out unchanged, for every
    /// host form, with and without port, path and userinfo.
    #[test]
    fn url_split_round_trips(
        host in prop_oneof![
            (1u8..=254, 0u8..=255, 0u8..=255, 1u8..=254).prop_map(|(a, b, c, d)| format!("{a}.{b}.{c}.{d}")),
            "[a-z][a-z0-9]{0,10}(\\.[a-z][a-z0-9]{0,8}){0,2}",
            (1u16.., any::<u16>(), any::<u16>()).prop_map(|(a, b, c)| format!("[2001:db8:{a:x}:{b:x}::{c:x}]")),
        ],
        port in proptest::option::of(1u16..=65535),
        path in "(/[A-Za-z0-9_.~,-]{1,12}){0,4}(\\?zq[a-z]{0,4}=[0-9]{1,3}(&zq[a-z]{0,4}=[0-9]{1,3}){0,2})?",
        user_pw in proptest::option::of(("[^:\\p{C}]{1,12}", "\\PC{0,12}")),
    ) {
        prop_assume!(!path.split(['/', '?']).any(|s| s == "." || s == ".."));
        let userinfo = user_pw.as_ref().map_or_else(String::new, |(u, p)| format!("{}:{}@", pct_all(u), pct_all(p)));
        let port_text = port.map_or_else(String::new, |p| format!(":{p}"));
        let src = format!("rtsp://{userinfo}{host}{port_text}{path}");
        let d = one(&src).unwrap_or_else(|r| panic!("{src}: {r}"));
        let bare = host.trim_matches(['[', ']']);
        let want_host = bare.parse::<std::net::Ipv6Addr>().map_or_else(|_| bare.to_owned(), |a| a.to_string());
        prop_assert_eq!(d.host.expose(), want_host);
        prop_assert_eq!(d.port.get(), port.unwrap_or(554));
        let want_path = if path.is_empty() { "/".to_owned() } else if path.starts_with('?') { format!("/{path}") } else { path.clone() };
        prop_assert_eq!(d.path.as_str(), want_path.as_str());
        let want_cred = user_pw;
        let got = d.credential.as_ref().map(|c| (c.user.clone(), c.password.expose_secret().to_owned()));
        prop_assert_eq!(got, want_cred);
    }
}

/// Every Unicode noncharacter: U+FDD0..=U+FDEF and U+xFFFE, U+xFFFF of each of the 17 planes.
fn noncharacters() -> Vec<char> {
    let mut v: Vec<char> = (0xFDD0u32..=0xFDEF).filter_map(char::from_u32).collect();
    for plane in 0u32..=16 {
        v.extend(char::from_u32(plane * 0x1_0000 + 0xFFFE));
        v.extend(char::from_u32(plane * 0x1_0000 + 0xFFFF));
    }
    v
}

/// TEST-9: the whole class. Exactly U+FFFE and U+FFFF are not XML characters, so a camera name
/// (an attribute value) holding one is malformed; the other 64 noncharacters are allowed by
/// XML 1.0 and parse. Element text is lenient by design: all 66 parse there. The oracle
/// predicate and the parser must agree on every one.
#[test]
fn every_noncharacter_agrees_between_parser_and_oracle() {
    let all = noncharacters();
    assert_eq!(all.len(), 66);
    for ch in all {
        let forbidden = matches!(u32::from(ch), 0xFFFE | 0xFFFF);
        assert_eq!(is_xml_char(ch), !forbidden, "U+{:04X}", u32::from(ch));
        let text = format!("a{ch}b");

        let mut named = Cam::new(&text, "rtsp://192.0.2.1/x");
        named.name = Some(text.clone());
        let oracle_ok = cams_are_xml_text(std::slice::from_ref(&named));
        let r = parse(doc(&[named]).as_bytes());
        if forbidden {
            assert!(!oracle_ok);
            assert!(
                matches!(r, Err(ImportError::Malformed { .. })),
                "U+{:04X}: {r:?}",
                u32::from(ch)
            );
        } else {
            assert!(oracle_ok);
            let i = r.unwrap_or_else(|e| panic!("U+{:04X}: {e:?}", u32::from(ch)));
            assert!(i.cameras.is_empty(), "U+{:04X}", u32::from(ch));
            assert_eq!(i.skipped.len(), 1);
            assert_eq!(i.skipped[0].reason, crate::SkipReason::NameRefused);
        }

        let setters: [fn(&mut Cam, String); 3] = [
            |c, s| c.source = Some(s),
            |c, s| c.login = Some(s),
            |c, s| c.password = Some(s),
        ];
        for set in setters {
            let mut c = Cam::new("Cam", "rtsp://192.0.2.1/x");
            set(&mut c, text.clone());
            assert!(cams_are_xml_text(std::slice::from_ref(&c)));
            let r = parse(doc(&[c]).as_bytes());
            assert!(r.is_ok(), "text U+{:04X}: {r:?}", u32::from(ch));
        }
    }
}

/// The shrunk failure of #258, pinned.
#[test]
fn pinned_fffe_name_is_malformed_not_a_camera() {
    let c = Cam::new("\u{fffe}", "rtsp://192.0.2.1/x");
    assert!(matches!(
        parse(doc(&[c]).as_bytes()),
        Err(ImportError::Malformed { .. })
    ));
}

/// Independent boundary table for `is_xml_char`, literal values from XML 1.0 production [2]
/// (`#x9 | #xA | #xD | [#x20-#xD7FF] | [#xE000-#xFFFD] | [#x10000-#x10FFFF]`). Surrogates
/// (U+D800..=U+DFFF) are not representable in a `char`, so they have no row.
#[test]
fn is_xml_char_boundaries() {
    let rows: [(u32, bool); 18] = [
        (0x0, false),
        (0x8, false),
        (0x9, true),
        (0xA, true),
        (0xB, false),
        (0xC, false),
        (0xD, true),
        (0xE, false),
        (0x1F, false),
        (0x20, true),
        (0x7F, true),
        (0xD7FF, true),
        (0xE000, true),
        (0xFFFD, true),
        (0xFFFE, false),
        (0xFFFF, false),
        (0x1_0000, true),
        (0x10_FFFF, true),
    ];
    for (cp, want) in rows {
        let c = char::from_u32(cp).expect("a scalar value");
        assert_eq!(is_xml_char(c), want, "U+{cp:04X}");
    }
}

/// A raw forbidden control character in a name attribute is malformed.
#[test]
fn raw_control_characters_in_a_name_are_malformed() {
    for ch in ['\u{1}', '\u{b}'] {
        let c = Cam::new(&format!("a{ch}b"), "rtsp://192.0.2.1/x");
        let r = parse(doc(&[c]).as_bytes());
        assert!(
            matches!(r, Err(ImportError::Malformed { .. })),
            "{ch:?}: {r:?}"
        );
    }
}
