//! Adversary round 1 (#316): attacks on the claims of the codec, each written as a test that
//! should pass if the code is correct.

#![expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::print_stderr,
    reason = "test code: deliberate wrapping byte patterns, small counters, a reported measurement"
)]

use wardenlens_baichuan::xml::XmlError;
use wardenlens_baichuan::{
    BodyCipher, BodyError, FrameParse, Header, LongClass, MsgId, Nonce, Opened, Protection,
    Request, Session, StatusToken, Tag, Variant, encode_request, parse_alarm_events, parse_frame,
    parse_login_reply, parse_nonce_reply, parse_service_ports, password_digest, user_digest,
};

fn body(inner: &str) -> Vec<u8> {
    format!("<?xml version=\"1.0\" encoding=\"UTF-8\" ?>\n<body>\n{inner}</body>\n").into_bytes()
}

const XOR_KEY_FROM_NOTE: [u8; 8] = [0x1f, 0x2d, 0x3c, 0x4b, 0x5a, 0x69, 0x78, 0xff];

// Note 5.2, independent oracle: out[i] = in[i] ^ key[(offset + i) mod 8] ^ offset, for every
// offset and lengths across several key periods.
#[test]
fn xor_equals_a_naive_oracle_for_every_offset() {
    for offset in 0..=255_u8 {
        for len in [0_usize, 1, 7, 8, 9, 17, 64] {
            let plain: Vec<u8> = (0..len).map(|i| (i * 31 + 7) as u8).collect();
            let want: Vec<u8> = plain
                .iter()
                .enumerate()
                .map(|(i, b)| b ^ XOR_KEY_FROM_NOTE[(offset as usize + i) % 8] ^ offset)
                .collect();
            let got = BodyCipher::Xor { offset }.seal(&plain).unwrap();
            assert_eq!(got, want, "offset {offset} len {len}");
        }
    }
}

// lib.rs claim: XML is bounded and a character XML does not allow is malformed. The text path
// refuses a control character; CDATA is character data too (XML 1.0 production [20] uses Char),
// so the same byte inside CDATA must be refused as well, not passed on as an `Other` token
// that reaches the session layer's logs.
#[test]
fn control_character_in_cdata_is_refused_like_in_text() {
    let ctrl = '\u{1b}';
    let in_text = body(&format!(
        "<AlarmEventList><AlarmEvent><channelId>0</channelId><status>MD{ctrl}[31m</status></AlarmEvent></AlarmEventList>\n"
    ));
    let text_verdict = parse_alarm_events(&in_text);
    assert!(
        matches!(
            text_verdict,
            Err(BodyError::Xml(XmlError::Malformed { .. }))
        ),
        "text path: {text_verdict:?}"
    );
    let in_cdata = body(&format!(
        "<AlarmEventList><AlarmEvent><channelId>0</channelId><status><![CDATA[MD{ctrl}[31m]]></status></AlarmEvent></AlarmEventList>\n"
    ));
    let cdata_verdict = parse_alarm_events(&in_cdata);
    assert!(
        matches!(
            cdata_verdict,
            Err(BodyError::Xml(XmlError::Malformed { .. }))
        ),
        "cdata path accepted a control character: {cdata_verdict:?}"
    );
}

// Same for NUL inside CDATA.
#[test]
fn nul_in_cdata_is_refused() {
    let xml = body(
        "<AlarmEventList><AlarmEvent><channelId>0</channelId><status><![CDATA[MD\u{0}x]]></status></AlarmEvent></AlarmEventList>\n",
    );
    let v = parse_alarm_events(&xml);
    assert!(
        matches!(v, Err(BodyError::Xml(XmlError::Malformed { .. }))),
        "{v:?}"
    );
}

// Note 9.5 and lib.rs: "No error or Debug output holds a password, digest, nonce or key". A
// login frame read back (a test double of the camera in #317 does exactly this) must not show
// the digests in `Debug`, in any rendering of the bytes.
#[test]
fn debug_of_an_opened_login_frame_does_not_show_the_digests() {
    let nonce = Nonce::new("WLTESTNONCE00001").unwrap();
    let user = user_digest("wl-user", &nonce);
    let pass = password_digest("correct horse", &nonce);
    let pass_text = pass.as_str().to_owned();
    let session = Session::new(Protection::Xor);
    let req = Request::Login {
        user,
        password: pass,
    };
    let bytes = encode_request(&req, 0, Tag::default(), &session).unwrap();
    let Ok(FrameParse::Frame { frame, .. }) =
        parse_frame(&bytes, wardenlens_baichuan::Stage::PreLogin)
    else {
        panic!("frame");
    };
    let Opened::Body(open) = frame.open(&session).unwrap() else {
        panic!("skipped");
    };
    // The digest as Debug renders bytes: "67, 69, ...".
    let rendered = format!("{:?}", pass_text.as_bytes());
    let inner = rendered.trim_start_matches('[').trim_end_matches(']');
    let dbg = format!("{open:?}");
    assert!(
        !dbg.contains(inner),
        "OpenBody Debug holds the password digest bytes"
    );
}

// Several frames back to back: `consumed` advances exactly, the next header starts right after.
#[test]
fn consecutive_frames_split_exactly_on_consumed() {
    let session = Session::new(Protection::Xor);
    let mut stream = Vec::new();
    let reqs = [
        Request::NonceRequest { level: 0x12 },
        Request::Subscribe,
        Request::Logout,
        Request::KeepAlive,
        Request::GetPorts,
    ];
    for (i, r) in reqs.iter().enumerate() {
        stream.extend(encode_request(r, 250, Tag::from_u24(i as u32), &session).unwrap());
    }
    let mut at = 0;
    let mut ids = Vec::new();
    while at < stream.len() {
        match parse_frame(&stream[at..], wardenlens_baichuan::Stage::PostLogin).unwrap() {
            FrameParse::Frame { frame, consumed } => {
                ids.push((frame.msg_id(), frame.header.tag.as_u24()));
                at += consumed;
            }
            FrameParse::NeedMore { total } => panic!("need {total} at {at}"),
        }
    }
    assert_eq!(
        ids,
        vec![
            (MsgId::Login, 0),
            (MsgId::Subscribe, 1),
            (MsgId::Logout, 2),
            (MsgId::KeepAlive, 3),
            (MsgId::GetPorts, 4)
        ]
    );
}

// MsgId mapping is a bijection on its subset and the identity elsewhere.
#[test]
fn msg_id_round_trips() {
    for id in (0..300_u32).chain([u32::MAX, u32::MAX - 1, 1 << 31]) {
        assert_eq!(MsgId::from_u32(id).as_u32(), id);
    }
}

// Every 24-bit tag survives a header write and read.
#[test]
fn tag_round_trips_through_a_header_for_sampled_values() {
    for n in [0_u32, 1, 0xff, 0x100, 0xffff, 0x1_0000, 0xff_ffff] {
        let h = Header {
            msg_id: 33,
            body_len: 0,
            channel: 251,
            tag: Tag::from_u24(n),
            variant: Variant::Long {
                class: LongClass::Camera,
                status: 200,
                payload_offset: 0,
            },
        };
        let bytes = h.to_bytes();
        let Ok(FrameParse::Frame { frame, .. }) =
            parse_frame(&bytes, wardenlens_baichuan::Stage::PostLogin)
        else {
            panic!()
        };
        assert_eq!(frame.header, h);
        assert_eq!(frame.header.tag.as_u24(), n);
    }
}

// Nonce reply: the nonce is hashed exactly as received, so padding whitespace must not be
// silently trimmed into a different nonce (refusal is fine).
#[test]
fn nonce_with_surrounding_whitespace_is_not_silently_altered() {
    let xml = body(
        "<Encryption version=\"1.1\">\n<type>md5</type>\n<nonce> ABC </nonce>\n</Encryption>\n",
    );
    assert_eq!(parse_nonce_reply(&xml), Err(BodyError::InvalidNonce));
}

// Note 7.3 recommendation: elements in any order, unknown children counted; an event whose
// status is only "none" is kept with an empty status (idle), not skipped.
#[test]
fn idle_event_is_kept_with_empty_status() {
    let xml = body(
        "<AlarmEventList version=\"1.1\">\n<AlarmEvent version=\"1.1\">\n<status>none</status>\n<channelId>3</channelId>\n</AlarmEvent>\n</AlarmEventList>\n",
    );
    let got = parse_alarm_events(&xml).unwrap();
    assert_eq!(got.events.len(), 1);
    assert_eq!(got.events[0].channel_id, 3);
    assert_eq!(got.events[0].status, Vec::<StatusToken>::new());
    assert!(!got.events[0].is_motion());
    assert_eq!(got.skipped_events, 0);
}

// Case matters (note 8): "md" is not motion, it is an Other token.
#[test]
fn status_is_case_sensitive() {
    let xml = body(
        "<AlarmEventList><AlarmEvent><channelId>0</channelId><status>md,None</status></AlarmEvent></AlarmEventList>\n",
    );
    let got = parse_alarm_events(&xml).unwrap();
    assert_eq!(
        got.events[0].status,
        vec![
            StatusToken::Other("md".to_owned()),
            StatusToken::Other("None".to_owned())
        ]
    );
}

// A second root or trailing junk after the root is refused.
#[test]
fn second_root_and_trailing_text_are_refused() {
    for tail in ["<body></body>", "junk", "&amp;", "<![CDATA[x]]>"] {
        let xml = format!("<body></body>{tail}");
        let v = parse_login_reply(xml.as_bytes());
        assert!(matches!(v, Err(BodyError::Xml(_))), "{tail}: {v:?}");
    }
}

// Message 37: a port of 0 or with a sign is not a real port value the camera sends. "+80"
// parses with Rust's u16 parser; the note says a port child holds the port number.
#[test]
fn port_with_plus_sign_is_refused() {
    let xml = body("<HttpPort version=\"1.1\">\n<httpPort>+80</httpPort>\n</HttpPort>\n");
    let v = parse_service_ports(&xml);
    assert_eq!(v, Err(BodyError::InvalidValue("httpPort")), "{v:?}");
}

// Worst-case CPU of one post-login push. The cap bounds memory; this measures the parse time of
// a body built to maximise the children() scans (4,095 sibling lists), against a flat body of
// the same element count read by the same parser. Reported, with a generous bound.
#[test]
fn many_sibling_lists_do_not_cost_quadratic_time() {
    let n = 4000;
    let lists: String = (0..n).map(|_| "<AlarmEventList/>").collect();
    let hostile = body(&lists);
    // Same element count and the same byte length: one list holding 4,000 unknown children of
    // a 15-byte name, read once each.
    let flat: String = (0..n).map(|_| "<Abcdefghijklmn/>").collect();
    let flat_body = body(&format!("<AlarmEventList>{flat}</AlarmEventList>"));
    assert!(flat_body.len() >= hostile.len());
    let t0 = std::time::Instant::now();
    for _ in 0..5 {
        let _ = parse_alarm_events(&hostile).unwrap();
    }
    let hostile_t = t0.elapsed();
    let t1 = std::time::Instant::now();
    for _ in 0..5 {
        let _ = parse_alarm_events(&flat_body).unwrap();
    }
    let flat_t = t1.elapsed();
    eprintln!("hostile {hostile_t:?} flat {flat_t:?}");
    assert!(
        hostile_t < flat_t * 10,
        "hostile {hostile_t:?} vs flat {flat_t:?}"
    );
}
