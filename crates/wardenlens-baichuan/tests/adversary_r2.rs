//! Adversary round 2 (#316): attacks on the round-2 changes (strict numbers, whitespace beside
//! children, the leaf cap at element close, the child index) and on the round-1 fixes.

#![expect(clippy::print_stderr, reason = "test code: a reported measurement")]

use std::time::Duration;

use wardenlens_baichuan::xml::{MAX_TEXT_BYTES, XmlError};
use wardenlens_baichuan::{
    BodyError, parse_alarm_events, parse_login_reply, parse_nonce_reply, parse_service_ports,
};

fn body(inner: &str) -> Vec<u8> {
    format!("<?xml version=\"1.0\" encoding=\"UTF-8\" ?>\n<body>\n{inner}</body>\n").into_bytes()
}

/// Characters `str::trim` removes that are not XML whitespace (XML 1.0 production 3, `S`, is
/// only space, tab, CR and LF). Built from code points so no escape is decoded in transit.
fn non_xml_spaces() -> Vec<(u32, char)> {
    [
        0x00A0_u32, 0x0085, 0x1680, 0x2003, 0x2028, 0x2029, 0x202F, 0x3000,
    ]
    .into_iter()
    .filter_map(|cp| char::from_u32(cp).map(|c| (cp, c)))
    .collect()
}

// The driver doc: "Numeric elements (ports, `channelId`, `timeStamp`) accept ASCII digits only."
// The verifiers' open choice is about XML whitespace around the digits; a no-break space or an
// ideographic space is not XML whitespace, and a write-back would not be the value as read.
#[test]
fn port_with_a_non_xml_unicode_space_is_refused() {
    for (cp, sp) in non_xml_spaces() {
        let xml = body(&format!(
            "<HttpPort version=\"1.1\">\n<httpPort>{sp}80</httpPort>\n</HttpPort>\n"
        ));
        assert_eq!(
            parse_service_ports(&xml),
            Err(BodyError::InvalidValue("httpPort")),
            "U+{cp:04X} before the digits"
        );
    }
}

#[test]
fn channel_id_and_time_stamp_with_a_non_xml_unicode_space_are_not_numbers() {
    for (cp, sp) in non_xml_spaces() {
        let xml = body(&format!(
            "<AlarmEventList><AlarmEvent><channelId>3{sp}</channelId><status>MD</status>\
             </AlarmEvent></AlarmEventList>"
        ));
        let got = parse_alarm_events(&xml).unwrap();
        assert!(got.events.is_empty(), "channelId with U+{cp:04X}");

        let xml = body(&format!(
            "<AlarmEventList><AlarmEvent><channelId>3</channelId><status>MD</status>\
             <timeStamp>{sp}1700000000</timeStamp></AlarmEvent></AlarmEventList>"
        ));
        let got = parse_alarm_events(&xml).unwrap();
        assert_eq!(got.events[0].time_stamp, None, "timeStamp with U+{cp:04X}");
    }
}

// XML whitespace around the digits is the open choice; it stays accepted (control row).
#[test]
fn xml_whitespace_around_port_digits_is_the_documented_choice() {
    let xml = body("<HttpPort version=\"1.1\">\n<httpPort>\r\n\t 80 \n</httpPort>\n</HttpPort>\n");
    assert_eq!(parse_service_ports(&xml).unwrap().entries[0].port, Some(80));
}

// Outside the root element only XML whitespace (`S`) may appear (XML 1.0 production 27, Misc).
// The parser checks `str::trim`, which also strips Unicode spaces.
#[test]
fn non_xml_space_after_the_root_is_malformed() {
    for (cp, sp) in non_xml_spaces() {
        let xml = format!("<body><DeviceInfo/></body>{sp}");
        assert!(
            matches!(
                parse_login_reply(xml.as_bytes()),
                Err(BodyError::Xml(XmlError::Malformed { .. }))
            ),
            "U+{cp:04X} after the root: {:?}",
            parse_login_reply(xml.as_bytes())
        );
    }
}

#[test]
fn non_xml_space_before_the_root_is_malformed() {
    for (cp, sp) in non_xml_spaces() {
        let xml = format!("{sp}<body><DeviceInfo/></body>");
        assert!(
            matches!(
                parse_login_reply(xml.as_bytes()),
                Err(BodyError::Xml(XmlError::Malformed { .. }))
            ),
            "U+{cp:04X} before the root: {:?}",
            parse_login_reply(xml.as_bytes())
        );
    }
}

// XML 1.0 section 2.8: the XML declaration, when present, is the very first thing in the
// document; a `<?xml` after whitespace is a reserved PI target and not well-formed.
#[test]
fn xml_declaration_after_leading_whitespace_is_malformed() {
    for lead in [" ", "\n", "\r\n\t"] {
        let xml = format!("{lead}<?xml version=\"1.0\" encoding=\"UTF-8\" ?>\n<body/>");
        assert!(
            parse_login_reply(xml.as_bytes()).is_err(),
            "{lead:?} before the declaration: {:?}",
            parse_login_reply(xml.as_bytes())
        );
    }
}

// Whitespace cap at the boundary, in a leaf, across several text pieces (a char reference splits
// the text into events): -1 and exact are read, +1 is refused.
#[test]
fn whitespace_leaf_split_by_a_char_reference_is_capped_at_exactly_max() {
    let at = |n: usize| {
        let half = " ".repeat(n - 1);
        let xml = format!("<body><Encryption><nonce>{half}&#32;</nonce></Encryption></body>");
        parse_nonce_reply(xml.as_bytes())
    };
    assert_eq!(at(MAX_TEXT_BYTES - 1), Err(BodyError::InvalidNonce));
    assert_eq!(at(MAX_TEXT_BYTES), Err(BodyError::InvalidNonce));
    assert_eq!(
        at(MAX_TEXT_BYTES + 1),
        Err(BodyError::Xml(XmlError::TextTooLong))
    );
}

// Whitespace before the first child of an element is free, but a non-blank piece that follows
// that whitespace with no child in between is mixed content: it all counts.
#[test]
fn whitespace_then_text_then_child_counts_the_whitespace() {
    let xml = format!(
        "<body>{}x<AlarmEventList/></body>",
        " ".repeat(MAX_TEXT_BYTES)
    );
    assert_eq!(
        parse_alarm_events(xml.as_bytes()),
        Err(BodyError::Xml(XmlError::TextTooLong))
    );
}

// Text in CDATA beside children: whitespace-only CDATA is treated like indentation, real CDATA
// text is counted toward the cap like any text.
#[test]
fn cdata_text_beside_children_is_counted() {
    let x = "x".repeat(MAX_TEXT_BYTES / 2 + 1);
    let xml = format!("<body><![CDATA[{x}]]><AlarmEventList/><![CDATA[{x}]]></body>");
    assert_eq!(
        parse_alarm_events(xml.as_bytes()),
        Err(BodyError::Xml(XmlError::TextTooLong))
    );
}

// TEST-5(c) form of the child-index ratios of `round2.rs` and `adversary.rs`: equal work per
// sample (the same element count, about the same byte length), samples alternating, the minimum
// of seven runs each, the denominator floored at 1 ms. Measured on the round-1 code (the
// quadratic `children`, a full scan per call): 60x to 170x; on the fixed code about 1x.
fn timed(xml: &[u8]) -> Duration {
    let t = std::time::Instant::now();
    assert!(parse_alarm_events(xml).is_ok());
    t.elapsed()
}

fn best_ratio(hostile: &[u8], flat: &[u8]) -> (Duration, Duration) {
    let mut best_h = Duration::MAX;
    let mut best_f = Duration::MAX;
    for _ in 0..7 {
        best_h = best_h.min(timed(hostile));
        best_f = best_f.min(timed(flat));
    }
    (best_h, best_f.max(Duration::from_millis(1)))
}

#[test]
fn equal_work_child_lookup_ratios_are_linear() {
    let n = 4000;
    let events: String = (0..n).map(|_| "<AlarmEvent/>").collect();
    let one_list = body(&format!("<AlarmEventList>{events}</AlarmEventList>"));
    let lists: String = (0..n).map(|_| "<AlarmEventList/>").collect();
    let many_lists = body(&lists);
    let unknown: String = (0..n).map(|_| "<Abcdefghijklmn/>").collect();
    let flat = body(&format!("<AlarmEventList>{unknown}</AlarmEventList>"));
    assert!(flat.len() >= one_list.len() && flat.len() >= many_lists.len());
    for (name, hostile) in [("one list", &one_list), ("many lists", &many_lists)] {
        let (h, f) = best_ratio(hostile, &flat);
        eprintln!(
            "{name}: {h:?} flat {f:?} ratio {:.2}",
            h.as_secs_f64() / f.as_secs_f64()
        );
        assert!(h < f * 10, "{name}: {h:?} vs {f:?}");
    }
}
