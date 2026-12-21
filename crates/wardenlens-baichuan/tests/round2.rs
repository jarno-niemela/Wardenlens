//! Round 2 of #316: strict numbers, whitespace between elements, linear child lookup, redaction
//! of whole frames and the plaintext login body buffer.

#![expect(clippy::print_stderr, reason = "test code: a reported measurement")]

use wardenlens_baichuan::xml::{MAX_TEXT_BYTES, XmlError};
use wardenlens_baichuan::{
    BodyError, FrameParse, Header, HeaderError, LongClass, Nonce, Opened, Protection, Request,
    Session, Stage, Tag, Variant, encode_request, login_body, parse_alarm_events, parse_frame,
    parse_frame_final, parse_nonce_reply, parse_service_ports, password_digest, user_digest,
};

fn body(inner: &str) -> Vec<u8> {
    format!("<?xml version=\"1.0\" encoding=\"UTF-8\" ?>\n<body>\n{inner}</body>\n").into_bytes()
}

fn event_list(inner: &str) -> String {
    format!("<AlarmEventList><AlarmEvent>{inner}</AlarmEvent></AlarmEventList>")
}

// Item 4: every numeric element is ASCII digits only.
#[test]
fn numbers_are_ascii_digits_only() {
    for bad in ["+80", "-1", "8 0", "0x50", "８０", "", "+0", "1e2", "8_0"] {
        let xml = body(&format!(
            "<HttpPort version=\"1.1\">\n<httpPort>{bad}</httpPort>\n</HttpPort>\n"
        ));
        assert_eq!(
            parse_service_ports(&xml),
            Err(BodyError::InvalidValue("httpPort")),
            "port {bad:?}"
        );
    }
    let ok = body("<HttpPort version=\"1.1\">\n<httpPort>080</httpPort>\n</HttpPort>\n");
    assert_eq!(parse_service_ports(&ok).unwrap().entries.len(), 1);

    for bad in ["+1", "-1", "1 2", "٣"] {
        let xml = body(&event_list(&format!(
            "<channelId>{bad}</channelId><status>MD</status>"
        )));
        let got = parse_alarm_events(&xml).unwrap();
        assert!(got.events.is_empty(), "channelId {bad:?}");
        assert_eq!(got.skipped_events, 1, "channelId {bad:?}");
    }
    for bad in ["+5", "-5", "5 5", "0x5", "5.0"] {
        let xml = body(&event_list(&format!(
            "<channelId>0</channelId><status>MD</status><timeStamp>{bad}</timeStamp>"
        )));
        let got = parse_alarm_events(&xml).unwrap();
        assert_eq!(got.events[0].time_stamp, None, "timeStamp {bad:?}");
        assert_eq!(got.ignored_elements, 1, "timeStamp {bad:?}");
    }
    let xml = body(&event_list(
        "<channelId>7</channelId><status>MD</status><timeStamp>1700000000</timeStamp>",
    ));
    let got = parse_alarm_events(&xml).unwrap();
    assert_eq!(got.events[0].channel_id, 7);
    assert_eq!(got.events[0].time_stamp, Some(1_700_000_000));
}

// Item 6: indentation between children is neither stored nor counted.
#[test]
fn heavily_indented_valid_bodies_are_read() {
    let indent = " ".repeat(MAX_TEXT_BYTES + 100);
    let xml = format!(
        "<body>\n{indent}<AlarmEventList>\n{indent}<AlarmEvent>\n{indent}<channelId>2</channelId>\n\
         {indent}<status>MD</status>\n{indent}</AlarmEvent>\n{indent}</AlarmEventList>\n{indent}</body>"
    );
    let got = parse_alarm_events(xml.as_bytes()).unwrap();
    assert_eq!(got.events.len(), 1);
    assert_eq!(got.events[0].channel_id, 2);
}

#[test]
fn whitespace_before_after_and_between_children_is_free_but_text_is_still_counted() {
    let ws = "\t\r\n ".repeat(2000);
    // Before the first child only.
    let before = format!("<body>{ws}<AlarmEventList/></body>");
    assert!(parse_alarm_events(before.as_bytes()).is_ok());
    // After the last child only.
    let trail = format!("<body><AlarmEventList/>{ws}</body>");
    assert!(parse_alarm_events(trail.as_bytes()).is_ok());
    // Real text still counts, before and after a child.
    let x = "x".repeat(3000);
    let two = format!("<body>{x}<AlarmEventList/>{x}</body>");
    assert_eq!(
        parse_alarm_events(two.as_bytes()),
        Err(BodyError::Xml(XmlError::TextTooLong))
    );
    // Whitespace then text in a leaf counts together.
    let leaf = format!(
        "<body><Encryption><nonce>{}a{}</nonce></Encryption></body>",
        " ".repeat(3000),
        " ".repeat(3000)
    );
    assert_eq!(
        parse_nonce_reply(leaf.as_bytes()),
        Err(BodyError::Xml(XmlError::TextTooLong))
    );
}

#[test]
fn a_leaf_of_only_whitespace_over_the_text_cap_is_still_refused() {
    let leaf = format!(
        "<body><Encryption><nonce>{}</nonce></Encryption></body>",
        " ".repeat(MAX_TEXT_BYTES + 1)
    );
    assert_eq!(
        parse_nonce_reply(leaf.as_bytes()),
        Err(BodyError::Xml(XmlError::TextTooLong))
    );
    let at_cap = format!(
        "<body><Encryption><nonce>{}</nonce></Encryption></body>",
        " ".repeat(MAX_TEXT_BYTES)
    );
    // At the cap the xml is read; the nonce itself is refused as not a nonce.
    assert_eq!(
        parse_nonce_reply(at_cap.as_bytes()),
        Err(BodyError::InvalidNonce)
    );
}

// Item 1, TEST-5(c): equal-work ratios against the same parser on a body of the same size
// whose lookups are not repeated. Quadratic code is 40x to 55x slower here; the bound is 10x.
fn timed(xml: &[u8]) -> std::time::Duration {
    let t = std::time::Instant::now();
    for _ in 0..5 {
        assert!(parse_alarm_events(xml).is_ok());
    }
    t.elapsed()
}

#[test]
fn one_list_with_thousands_of_events_does_not_cost_quadratic_time() {
    let n = 4000;
    let events: String = (0..n).map(|_| "<AlarmEvent/>").collect();
    let hostile = body(&format!("<AlarmEventList>{events}</AlarmEventList>"));
    let flat: String = (0..n).map(|_| "<Abcdefghijk/>").collect();
    let flat_body = body(&format!("<AlarmEventList>{flat}</AlarmEventList>"));
    let (h, f) = (timed(&hostile), timed(&flat_body));
    eprintln!("one list: events {h:?} unknown {f:?}");
    assert!(
        h < f * 10 + std::time::Duration::from_millis(5),
        "{h:?} vs {f:?}"
    );
}

// Items 3: Debug of frames and opened bodies shows no body byte, in any rendering.
fn rendered_bytes(s: &str) -> String {
    let r = format!("{:?}", s.as_bytes());
    r.trim_start_matches('[').trim_end_matches(']').to_owned()
}

#[test]
fn debug_of_frames_and_opened_bodies_never_shows_body_bytes() {
    let nonce_text = "WLNONCESEED0042";
    let reply = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" ?>\n<body>\n<Encryption version=\"1.1\">\n\
         <type>md5</type>\n<nonce>{nonce_text}</nonce>\n</Encryption>\n</body>\n"
    );
    let header = Header {
        msg_id: 1,
        body_len: u32::try_from(reply.len()).unwrap(),
        channel: 0,
        tag: Tag::default(),
        variant: Variant::Long {
            class: LongClass::Modern,
            status: 200,
            payload_offset: 0,
        },
    };
    let mut bytes = header.to_bytes();
    bytes.extend_from_slice(reply.as_bytes());
    let session = Session::new(Protection::None);
    let Ok(FrameParse::Frame { frame, .. }) = parse_frame(&bytes, Stage::PreLogin) else {
        panic!("frame");
    };
    let Opened::Body(open) = frame.open(&session).unwrap() else {
        panic!("skipped");
    };
    assert_eq!(
        parse_nonce_reply(&open.payload).unwrap(),
        Nonce::new(nonce_text).unwrap()
    );
    for dbg in [format!("{frame:?}"), format!("{open:?}")] {
        assert!(!dbg.contains(nonce_text), "{dbg}");
        assert!(!dbg.contains(&rendered_bytes(nonce_text)), "{dbg}");
        assert!(
            dbg.contains(&format!("payload_len: {}", reply.len())),
            "{dbg}"
        );
    }

    // An opened login frame, under XOR and in the clear.
    let n = Nonce::new("WLTESTNONCE00001").unwrap();
    for protection in [Protection::Xor, Protection::None] {
        let session = Session::new(protection);
        let pass = password_digest("correct horse", &n);
        let pass_text = pass.as_str().to_owned();
        let req = Request::Login {
            user: user_digest("wl-user", &n),
            password: pass,
        };
        let bytes = encode_request(&req, 0, Tag::default(), &session).unwrap();
        let Ok(FrameParse::Frame { frame, .. }) = parse_frame(&bytes, Stage::PreLogin) else {
            panic!("frame");
        };
        let Opened::Body(open) = frame.open(&session).unwrap() else {
            panic!("skipped");
        };
        for dbg in [format!("{frame:?}"), format!("{open:?}")] {
            assert!(!dbg.contains(&pass_text), "{dbg}");
            assert!(!dbg.contains(&rendered_bytes(&pass_text)), "{dbg}");
        }
    }
}

// Item 5: the login body is one allocation (a growth would leave an unwiped copy) and its
// capacity is never exceeded by the longest body.
#[test]
fn login_body_never_reallocates() {
    let n = Nonce::new("WLTESTNONCE00001").unwrap();
    let body = login_body(&user_digest("u", &n), &password_digest("p", &n));
    assert!(body.len() < 512, "{}", body.len());
    assert_eq!(body.capacity(), 512);
}

// Item 9: an empty buffer at the end of a stream.
#[test]
fn final_parse_of_an_empty_buffer_is_truncated_with_nothing_held() {
    let r = parse_frame_final(&[], Stage::PostLogin);
    assert!(
        matches!(r, Err(HeaderError::Truncated { have: 0, .. })),
        "{r:?}"
    );
}
