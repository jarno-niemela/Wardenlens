//! Properties (TEST-3): arbitrary and truncated input never panics and never asks for more than
//! the cap; encode then decode is the identity for every request and cipher; ciphers invert.
//! Generators are shaped to reach the branches they target (counted in `*_reaches_*` tests).

#![expect(
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::unwrap_used,
    reason = "test code: bounded loop counters, small widening casts and helpers outside #[test]"
)]

use proptest::prelude::*;
use wardenlens_baichuan::{
    BodyCipher, BodyError, EncodeError, Frame, FrameParse, Header, HeaderError, HeaderParse,
    LONG_HEADER_LEN, LongClass, MAX_BODY_POST_LOGIN, MAX_BODY_PRE_LOGIN, Nonce, Opened, Protection,
    Request, SHORT_HEADER_LEN, ServiceEntry, ServiceKind, Session, SetPortsForm, ShortClass, Stage,
    Tag, Variant, aes_key, encode_request, parse_alarm_events, parse_extension, parse_frame,
    parse_header, parse_link_type, parse_login_reply, parse_nonce_reply, parse_service_ports,
    password_digest, user_digest,
};

fn stage() -> impl Strategy<Value = Stage> {
    prop_oneof![Just(Stage::PreLogin), Just(Stage::PostLogin)]
}

fn variant(body_len: u32) -> impl Strategy<Value = Variant> {
    prop_oneof![
        (
            prop_oneof![Just(ShortClass::Legacy), Just(ShortClass::NonceReply)],
            any::<u8>(),
            any::<u8>()
        )
            .prop_map(|(class, level, marker)| Variant::Short {
                class,
                level,
                marker
            }),
        (
            prop_oneof![Just(LongClass::Modern), Just(LongClass::Camera)],
            any::<u16>(),
            0..=body_len
        )
            .prop_map(|(class, status, payload_offset)| Variant::Long {
                class,
                status,
                payload_offset
            }),
    ]
}

fn header() -> impl Strategy<Value = Header> {
    (any::<u32>(), 0..=2048_u32, any::<u8>(), any::<[u8; 3]>()).prop_flat_map(
        |(msg_id, body_len, channel, tag)| {
            variant(body_len).prop_map(move |variant| Header {
                msg_id,
                body_len,
                channel,
                tag: Tag(tag),
                variant,
            })
        },
    )
}

proptest! {
    // Ticket: decode(arbitrary bytes) never panics and never buffers beyond the cap.
    #[test]
    fn arbitrary_bytes_never_panic_and_never_ask_beyond_the_cap(
        bytes in proptest::collection::vec(any::<u8>(), 0..64), stage in stage()
    ) {
        check_bounds(&bytes, stage);
    }

    // The same with the magic and a valid class forced, so the length checks are reached.
    #[test]
    fn magic_prefixed_bytes_reach_the_length_checks(
        tail in proptest::collection::vec(any::<u8>(), 0..40),
        class in prop_oneof![Just([0x14_u8, 0x64]), Just([0x14, 0x65]), Just([0x14, 0x66]), Just([0, 0])],
        stage in stage(),
    ) {
        let mut bytes = vec![0xf0, 0xde, 0xbc, 0x0a];
        bytes.extend(tail.iter().take(14));
        bytes.resize(18, 0);
        bytes.extend(class);
        bytes.extend(tail.iter().skip(14));
        check_bounds(&bytes, stage);
    }

    // Oracle independent of the parser: expected result computed from the fields.
    #[test]
    fn long_header_verdict_matches_an_independent_oracle(
        body_len in prop_oneof![any::<u32>(), 0..=(MAX_BODY_POST_LOGIN + 2)],
        offset in prop_oneof![any::<u32>(), 0..=(MAX_BODY_POST_LOGIN + 2)],
        stage in stage(),
    ) {
        let mut b = Vec::new();
        b.extend([0xf0, 0xde, 0xbc, 0x0a, 1, 0, 0, 0]);
        b.extend(body_len.to_le_bytes());
        b.extend([0, 0, 0, 0, 200, 0, 0x14, 0x64]);
        b.extend(offset.to_le_bytes());
        let cap = match stage { Stage::PreLogin => MAX_BODY_PRE_LOGIN, Stage::PostLogin => MAX_BODY_POST_LOGIN };
        let got = parse_header(&b, stage);
        if body_len > cap {
            prop_assert!(matches!(got, Err(HeaderError::BodyTooLarge { len, max }) if len == body_len && max == cap), "unexpected verdict {:?}", got);
        } else if offset > body_len {
            prop_assert!(matches!(got, Err(HeaderError::PayloadOffsetBeyondBody { .. })), "unexpected verdict {:?}", got);
        } else {
            prop_assert!(matches!(got, Ok(HeaderParse::Complete(h)) if h.body_len == body_len), "unexpected verdict {:?}", got);
        }
    }

    // Round trip: any header with its offset inside the body writes and reads back unchanged.
    #[test]
    fn header_write_then_parse_is_the_identity(h in header()) {
        let bytes = h.to_bytes();
        prop_assert_eq!(bytes.len(), h.header_len());
        prop_assert!(bytes.len() == SHORT_HEADER_LEN || bytes.len() == LONG_HEADER_LEN);
        prop_assert_eq!(parse_header(&bytes, Stage::PostLogin), Ok(HeaderParse::Complete(h)));
    }

    // Truncation sweep over every prefix of a whole frame.
    #[test]
    fn every_prefix_of_a_frame_is_need_more_until_complete(
        h in header(), fill in any::<u8>()
    ) {
        let mut buf = h.to_bytes();
        buf.extend(std::iter::repeat_n(fill, h.body_len as usize));
        for n in 0..buf.len() {
            let r = parse_frame(&buf[..n], Stage::PostLogin).unwrap();
            prop_assert!(matches!(r, FrameParse::NeedMore { total } if total > n && total <= buf.len()), "unexpected verdict {:?}", r);
        }
        let r = parse_frame(&buf, Stage::PostLogin).unwrap();
        prop_assert!(matches!(r, FrameParse::Frame { consumed, .. } if consumed == buf.len()), "unexpected verdict {:?}", r);
    }

    #[test]
    fn xor_is_an_involution_for_every_offset_and_length(
        offset in any::<u8>(), data in proptest::collection::vec(any::<u8>(), 0..300)
    ) {
        let c = BodyCipher::Xor { offset };
        let sealed = c.seal(&data).unwrap();
        prop_assert_eq!(sealed.len(), data.len());
        prop_assert_eq!(c.seal(&sealed).unwrap(), data.clone());
        prop_assert_eq!(c.unseal(&sealed).unwrap(), data);
    }

    #[test]
    fn aes_round_trips_any_length(
        data in proptest::collection::vec(any::<u8>(), 0..300),
        nonce in "[!-%'-;=?-~]{1,64}", pw in "\\PC{0,24}",
    ) {
        let key = aes_key(&Nonce::new(&nonce).unwrap(), &pw);
        let c = BodyCipher::Aes(&key);
        let sealed = c.seal(&data).unwrap();
        prop_assert_eq!(sealed.len(), data.len());
        prop_assert_eq!(c.unseal(&sealed).unwrap(), data);
    }

    // Every typed parser on arbitrary bytes, and on every prefix of a valid document.
    #[test]
    fn typed_parsers_never_panic_on_arbitrary_bytes(bytes in proptest::collection::vec(any::<u8>(), 0..400)) {
        parsers(&bytes);
    }

    #[test]
    fn typed_parsers_never_panic_on_any_prefix_of_a_valid_body(cut in 0..2000_usize) {
        let doc = VALID.as_bytes();
        parsers(&doc[..cut.min(doc.len())]);
    }

    // P4: well-formed documents with hostile (multibyte) text in every component.
    #[test]
    fn well_formed_bodies_with_hostile_text_parse_or_are_refused_cleanly(
        status in "\\PC{0,80}", ai in "\\PC{0,80}", ch in "\\PC{0,8}", port in "\\PC{0,8}",
    ) {
        let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        let alarm = format!(
            "<body><AlarmEventList><AlarmEvent><channelId>{}</channelId><status>{}</status><AItype>{}</AItype></AlarmEvent></AlarmEventList></body>",
            esc(&ch), esc(&status), esc(&ai));
        let ports = format!("<body><HttpPort><httpPort>{}</httpPort></HttpPort></body>", esc(&port));
        let _ = parse_alarm_events(alarm.as_bytes());
        let _ = parse_service_ports(ports.as_bytes());
        // Well-formed status text is kept token by token, never mangled into a panic.
        if let Ok(got) = parse_alarm_events(alarm.as_bytes()) {
            for e in got.events {
                prop_assert!(e.status.len() <= wardenlens_baichuan::MAX_TOKENS);
                prop_assert!(e.ai_types.len() <= wardenlens_baichuan::MAX_TOKENS);
            }
        }
    }

    // encode then decode is the identity, for every message and every cipher (note 9.5).
    #[test]
    fn requests_round_trip_through_every_protection(
        channel in prop_oneof![Just(0_u8), Just(250), Just(251), Just(255), any::<u8>()],
        tag in any::<[u8; 3]>(),
        port in any::<u16>(), enable in any::<bool>(), svc in 0..6_usize, which in 0..7_usize,
        prot in prop_oneof![Just(Protection::None), Just(Protection::Xor), Just(Protection::Aes)],
        whole in any::<bool>(),
    ) {
        let nonce = Nonce::new("WLTESTNONCE00001").unwrap();
        let session = {
            let s = Session::new(prot);
            if prot == Protection::Aes { s.with_key(aes_key(&nonce, "correct horse")) } else { s }
        };
        let service = [ServiceKind::Server, ServiceKind::Http, ServiceKind::Https, ServiceKind::Rtsp, ServiceKind::Rtmp, ServiceKind::Onvif][svc];
        let entry = ServiceEntry { service, port: Some(port), enable: Some(enable) };
        let form = if whole { SetPortsForm::WholeElement } else { SetPortsForm::EnableOnly };
        let req = match which {
            0 => Request::NonceRequest { level: 0x12 },
            1 => Request::Login { user: user_digest("u", &nonce), password: password_digest("p", &nonce) },
            2 => Request::Subscribe,
            3 => Request::GetPorts,
            4 => Request::SetPorts { entry, form },
            5 => Request::KeepAlive,
            _ => Request::Logout,
        };
        if which == 4 && service == ServiceKind::Server {
            let err = encode_request(&req, channel, Tag(tag), &session).unwrap_err();
            prop_assert!(matches!(err, EncodeError::Body(BodyError::ServerPortNotWritable)), "unexpected {:?}", err);
            return Ok(());
        }
        let bytes = encode_request(&req, channel, Tag(tag), &session).unwrap();
        let FrameParse::Frame { frame, consumed } = parse_frame(&bytes, Stage::PostLogin).unwrap() else {
            return Err(TestCaseError::fail("incomplete frame"));
        };
        prop_assert_eq!(consumed, bytes.len());
        prop_assert_eq!((frame.header.channel, frame.header.tag), (channel, Tag(tag)));
        let expect_id = [1, 1, 31, 37, 36, 93, 2][which];
        prop_assert_eq!(frame.header.msg_id, expect_id);
        match frame.header.variant {
            Variant::Short { class, level, marker } => {
                prop_assert_eq!((which, class, level, marker), (0, ShortClass::Legacy, 0x12, 0xdc));
                prop_assert_eq!(frame.header.body_len, 0);
            }
            Variant::Long { class, status, payload_offset } => {
                prop_assert_eq!((class, status, payload_offset), (LongClass::Modern, 0, 0));
                prop_assert_eq!(frame.header.body_len as usize, frame.payload.len());
            }
        }
        prop_assert!(frame.extension.is_empty());
        decode_and_check(&frame, &session, which, entry, whole)?;
    }
}

fn decode_and_check(
    frame: &Frame<'_>,
    session: &Session,
    which: usize,
    entry: ServiceEntry,
    whole: bool,
) -> Result<(), TestCaseError> {
    let Opened::Body(open) = frame.open(session).unwrap() else {
        return Err(TestCaseError::fail("skipped"));
    };
    match which {
        4 => {
            let got = parse_service_ports(&open.payload).unwrap();
            let want = ServiceEntry {
                port: whole.then_some(entry.port).flatten(),
                ..entry
            };
            prop_assert_eq!(got.entries, vec![want]);
        }
        1 | 6 => {
            let text = String::from_utf8(open.payload).unwrap();
            prop_assert!(
                text.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\" ?>\n<body>\n<LoginUser")
            );
            prop_assert_eq!(text.contains("<userName>"), which == 1);
        }
        _ => prop_assert!(open.payload.is_empty()),
    }
    Ok(())
}

fn check_bounds(bytes: &[u8], stage: Stage) {
    let cap = match stage {
        Stage::PreLogin => MAX_BODY_PRE_LOGIN,
        Stage::PostLogin => MAX_BODY_POST_LOGIN,
    } as usize;
    match parse_frame(bytes, stage) {
        Ok(FrameParse::NeedMore { total }) => {
            assert!(
                total > bytes.len() && total <= LONG_HEADER_LEN + cap,
                "total {total}"
            );
        }
        Ok(FrameParse::Frame { frame, consumed }) => {
            assert!(consumed <= bytes.len());
            assert_eq!(
                frame.extension.len() + frame.payload.len(),
                frame.header.body_len as usize
            );
            assert!(frame.header.body_len as usize <= cap);
        }
        Err(_) => {}
    }
}

fn parsers(bytes: &[u8]) {
    let _ = parse_alarm_events(bytes);
    let _ = parse_service_ports(bytes);
    let _ = parse_nonce_reply(bytes);
    let _ = parse_login_reply(bytes);
    let _ = parse_extension(bytes);
    let _ = parse_link_type(bytes);
}

const VALID: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" ?>\n<body>\n<AlarmEventList version=\"1.1\">\n<AlarmEvent version=\"1.1\">\n<channelId>0</channelId>\n<status>MD</status>\n<AItype>people</AItype>\n<recording>0</recording>\n<timeStamp>0</timeStamp>\n</AlarmEvent>\n</AlarmEventList>\n<HttpPort><httpPort>80</httpPort></HttpPort></body>\n";

// P7: the generators reach their targets, counted rather than assumed.
#[test]
fn generators_reach_the_interesting_branches() {
    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;
    let mut runner = TestRunner::deterministic();
    let (mut too_large, mut bad_offset, mut ok, mut short_ok) = (0, 0, 0, 0);
    let strat = (
        prop_oneof![any::<u32>(), 0..=(MAX_BODY_POST_LOGIN + 2)],
        prop_oneof![any::<u32>(), 0..=(MAX_BODY_POST_LOGIN + 2)],
    );
    for _ in 0..2000 {
        let (body_len, offset) = strat.new_tree(&mut runner).unwrap().current();
        if body_len > MAX_BODY_POST_LOGIN {
            too_large += 1;
        } else if offset > body_len {
            bad_offset += 1;
        } else {
            ok += 1;
        }
    }
    let hs = header();
    for _ in 0..200 {
        let h = hs.new_tree(&mut runner).unwrap().current();
        if matches!(h.variant, Variant::Short { .. }) {
            short_ok += 1;
        }
    }
    assert!(
        too_large > 100 && bad_offset > 100 && ok > 100 && short_ok > 40,
        "{too_large} {bad_offset} {ok} {short_ok}"
    );
}
