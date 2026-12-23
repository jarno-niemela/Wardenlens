//! Typed XML bodies (note sections 6.1, 7.3, 7.4, 7.5, 7.6, 3.5) and the XML limits (ADR 0012
//! 5.1). Bodies are written by hand from the note's tables, not produced by the code under test.

use wardenlens_baichuan::xml::{MAX_ATTR_BYTES, MAX_DEPTH, MAX_ELEMENTS, MAX_TEXT_BYTES, XmlError};
use wardenlens_baichuan::{
    AiToken, BodyError, MAX_EVENTS, MAX_TOKEN_BYTES, MAX_TOKENS, Nonce, ServiceEntry, ServiceKind,
    SetPortsForm, StatusToken, parse_alarm_events, parse_extension, parse_link_type,
    parse_login_reply, parse_nonce_reply, parse_service_ports, set_ports_body,
};

fn body(inner: &str) -> Vec<u8> {
    format!("<?xml version=\"1.0\" encoding=\"UTF-8\" ?>\n<body>\n{inner}</body>\n").into_bytes()
}

fn event(inner: &str) -> String {
    format!(
        "<AlarmEventList version=\"1.1\">\n<AlarmEvent version=\"1.1\">\n{inner}</AlarmEvent>\n</AlarmEventList>\n"
    )
}

// Note 7.3, 9.5: status and AItype value table.
#[test]
fn alarm_status_and_aitype_tables() {
    use AiToken::{DogCat, Face, People, Vehicle};
    let other = |s: &str| StatusToken::Other(s.to_owned());
    let ai_other = |s: &str| AiToken::Other(s.to_owned());
    let status_cases: Vec<(&str, Vec<StatusToken>)> = vec![
        ("MD", vec![StatusToken::Motion]),
        ("none", vec![]),
        ("MD,visitor", vec![StatusToken::Motion, other("visitor")]),
        (" MD , tamper ", vec![StatusToken::Motion, other("tamper")]),
        ("zzz_unknown", vec![other("zzz_unknown")]),
        ("MD,MD", vec![StatusToken::Motion]),
        ("", vec![]),
    ];
    for (text, want) in status_cases {
        let xml = body(&event(&format!(
            "<channelId>0</channelId>\n<status>{text}</status>\n"
        )));
        let got = parse_alarm_events(&xml).unwrap();
        assert_eq!(got.events.len(), 1, "{text:?}");
        assert_eq!(got.events[0].status, want, "{text:?}");
        assert_eq!(
            got.events[0].is_motion(),
            want_motion(&got.events[0].status)
        );
    }
    let ai_cases: Vec<(Option<&str>, Vec<AiToken>)> = vec![
        (None, vec![]),
        (Some("none"), vec![]),
        (Some("people,vehicle"), vec![People, Vehicle]),
        (Some("dog_cat, face"), vec![DogCat, Face]),
        (Some("other"), vec![ai_other("other")]),
        (Some("zebra"), vec![ai_other("zebra")]),
    ];
    for (text, want) in ai_cases {
        let ai = text.map_or(String::new(), |t| format!("<AItype>{t}</AItype>\n"));
        let xml = body(&event(&format!(
            "<channelId>0</channelId>\n<status>none</status>\n{ai}"
        )));
        let got = parse_alarm_events(&xml).unwrap();
        assert_eq!(got.events[0].ai_types, want, "{text:?}");
    }
}

fn want_motion(s: &[StatusToken]) -> bool {
    s.contains(&StatusToken::Motion)
}

#[test]
fn alarm_list_with_several_events_any_order_unknown_siblings_and_fields() {
    let xml = body(
        "<AlarmEventList version=\"1.1\">\n\
<AlarmEvent version=\"1.1\">\n<timeStamp>1234</timeStamp>\n<recording>1</recording>\n<status>MD</status>\n<channelId>3</channelId>\n<smartAiTypeList><x>1</x></smartAiTypeList>\n</AlarmEvent>\n\
<DayNightEvent version=\"1.1\"><mode>day</mode></DayNightEvent>\n\
<AlarmEvent version=\"1.1\">\n<channelId>4</channelId>\n<status>none</status>\n<AItype>people,vehicle</AItype>\n<recording>0</recording>\n<timeStamp>0</timeStamp>\n</AlarmEvent>\n\
</AlarmEventList>\n<Other/>\n",
    );
    let got = parse_alarm_events(&xml).unwrap();
    assert_eq!(got.events.len(), 2);
    let a = &got.events[0];
    assert_eq!(
        (a.channel_id, a.recording, a.time_stamp),
        (3, Some(true), Some(1234))
    );
    assert!(a.is_motion());
    let b = &got.events[1];
    assert_eq!(
        (b.channel_id, b.recording, b.time_stamp),
        (4, Some(false), Some(0))
    );
    assert!(!b.is_motion());
    assert_eq!(b.ai_types, vec![AiToken::People, AiToken::Vehicle]);
    // smartAiTypeList, DayNightEvent and Other are ignored and counted.
    assert_eq!(got.ignored_elements, 3);
    assert_eq!(got.skipped_events, 0);
}

#[test]
fn alarm_event_without_usable_channel_or_status_is_skipped_and_counted() {
    for inner in [
        "<status>MD</status>\n",
        "<channelId>0</channelId>\n",
        "<channelId>70000</channelId>\n<status>MD</status>\n",
        "<channelId>x</channelId>\n<status>MD</status>\n",
    ] {
        let got = parse_alarm_events(&body(&event(inner))).unwrap();
        assert!(got.events.is_empty(), "{inner}");
        assert_eq!(got.skipped_events, 1, "{inner}");
    }
}

#[test]
fn alarm_unusable_optional_and_repeated_fields_are_counted_not_fatal() {
    let xml = body(&event(
        "<channelId>0</channelId>\n<channelId>9</channelId>\n<status>MD</status>\n<recording>maybe</recording>\n<timeStamp>-1</timeStamp>\n",
    ));
    let got = parse_alarm_events(&xml).unwrap();
    assert_eq!(got.events[0].channel_id, 0, "the first channelId wins");
    assert_eq!(
        (got.events[0].recording, got.events[0].time_stamp),
        (None, None)
    );
    assert_eq!(got.ignored_elements, 3);
}

// A repeated `status` or `channelId` is flagged, each by its own flag, and the first is kept.
#[test]
fn alarm_repeated_status_and_channel_are_flagged() {
    const CHANNEL: &str = "<channelId>0</channelId>";
    const STATUS: &str = "<status>MD</status>";
    const NONE: &str = "<status>none</status>";
    for (inner, channel, status) in [
        ([CHANNEL, STATUS, "<AItype>a</AItype>"], false, false),
        ([CHANNEL, STATUS, NONE], false, true),
        ([CHANNEL, CHANNEL, STATUS], true, false),
    ] {
        let got = parse_alarm_events(&body(&event(&inner.concat()))).unwrap();
        let e = &got.events[0];
        assert_eq!((e.channel_repeated, e.status_repeated), (channel, status));
        assert_eq!((e.channel_id, e.is_motion()), (0, true));
        assert_eq!(got.ignored_elements, usize::from(channel || status));
    }
}

// Caps at -1, exact and +1.
#[test]
fn alarm_event_count_and_token_caps() {
    let one =
        "<AlarmEvent version=\"1.1\"><channelId>0</channelId><status>none</status></AlarmEvent>";
    for (n, kept, skipped) in [
        (MAX_EVENTS - 1, MAX_EVENTS - 1, 0),
        (MAX_EVENTS, MAX_EVENTS, 0),
        (MAX_EVENTS + 1, MAX_EVENTS, 1),
    ] {
        let xml = body(&format!(
            "<AlarmEventList>{}</AlarmEventList>",
            one.repeat(n)
        ));
        let got = parse_alarm_events(&xml).unwrap();
        assert_eq!(
            (got.events.len(), got.skipped_events),
            (kept, skipped),
            "{n} events"
        );
    }
    for (n, kept, dropped) in [
        (MAX_TOKENS - 1, MAX_TOKENS - 1, 0),
        (MAX_TOKENS, MAX_TOKENS, 0),
        (MAX_TOKENS + 1, MAX_TOKENS, 1),
    ] {
        let toks: Vec<String> = (0..n).map(|i| format!("t{i}")).collect();
        let xml = body(&event(&format!(
            "<channelId>0</channelId><status>{}</status>",
            toks.join(",")
        )));
        let got = parse_alarm_events(&xml).unwrap();
        assert_eq!(
            (got.events[0].status.len(), got.dropped_tokens),
            (kept, dropped),
            "{n} tokens"
        );
    }
    for (len, dropped) in [
        (MAX_TOKEN_BYTES - 1, 0),
        (MAX_TOKEN_BYTES, 0),
        (MAX_TOKEN_BYTES + 1, 1),
    ] {
        let xml = body(&event(&format!(
            "<channelId>0</channelId><status>{}</status>",
            "a".repeat(len)
        )));
        let got = parse_alarm_events(&xml).unwrap();
        assert_eq!(got.dropped_tokens, dropped, "token of {len} bytes");
        assert_eq!(got.events[0].status.len(), 1 - dropped);
    }
}

#[test]
fn alarm_numeric_fields_tolerate_surrounding_whitespace() {
    let xml = body(&event(
        "<channelId> 7 </channelId>\n<status>MD</status>\n<recording>\n1\n</recording>\n<timeStamp> 55 </timeStamp>\n",
    ));
    let got = parse_alarm_events(&xml).unwrap();
    let e = &got.events[0];
    assert_eq!(
        (e.channel_id, e.recording, e.time_stamp),
        (7, Some(true), Some(55))
    );
    assert_eq!(got.ignored_elements, 0);
}

#[test]
fn alarm_other_tokens_are_countable() {
    let xml = body(&event(
        "<channelId>0</channelId><status>MD,visitor</status><AItype>people,x,y</AItype>",
    ));
    let got = parse_alarm_events(&xml).unwrap();
    assert_eq!(got.events[0].other_tokens(), 3);
}

#[test]
fn alarm_body_without_a_list_is_empty_not_an_error() {
    let got = parse_alarm_events(&body("<Else/>")).unwrap();
    assert_eq!(got.events.len(), 0);
    assert_eq!(got.ignored_elements, 1);
}

#[test]
fn wrong_root_and_non_xml_are_refused() {
    let err = parse_alarm_events(b"<?xml version=\"1.0\"?><nobody/>").unwrap_err();
    assert_eq!(err, BodyError::WrongRoot { expected: "body" });
    assert!(matches!(
        parse_alarm_events(b"not xml at all"),
        Err(BodyError::Xml(XmlError::Malformed { .. }))
    ));
    assert_eq!(
        parse_alarm_events(b"  \n").unwrap_err(),
        BodyError::Xml(XmlError::Empty)
    );
    assert_eq!(
        parse_alarm_events(&[0xff, 0xfe, b'<']).unwrap_err(),
        BodyError::Xml(XmlError::NotUtf8)
    );
}

const SIX: &str = "<ServerPort version=\"1.1\"><serverPort>9000</serverPort><enable>1</enable></ServerPort>\n\
<HttpPort version=\"1.1\"><httpPort>80</httpPort><enable>1</enable></HttpPort>\n\
<HttpsPort version=\"1.1\"><httpsPort>443</httpsPort><enable>0</enable></HttpsPort>\n\
<RtspPort version=\"1.1\"><rtspPort>554</rtspPort></RtspPort>\n\
<RtmpPort version=\"1.1\"><rtmpPort>1935</rtmpPort><enable>0</enable></RtmpPort>\n\
<OnvifPort version=\"1.1\"><onvifPort>8000</onvifPort><enable>1</enable></OnvifPort>\n";

// Note 7.4, 9.5.
#[test]
fn service_ports_all_six_elements_with_enable_absent_once() {
    let got = parse_service_ports(&body(SIX)).unwrap();
    let e = |service, port, enable| ServiceEntry {
        service,
        port: Some(port),
        enable,
    };
    assert_eq!(
        got.entries,
        vec![
            e(ServiceKind::Server, 9000, Some(true)),
            e(ServiceKind::Http, 80, Some(true)),
            e(ServiceKind::Https, 443, Some(false)),
            e(ServiceKind::Rtsp, 554, None),
            e(ServiceKind::Rtmp, 1935, Some(false)),
            e(ServiceKind::Onvif, 8000, Some(true)),
        ]
    );
    assert_eq!((got.unmodelled_elements, got.ignored_children), (0, 0));
}

// ADR 0012 5.1 as amended by #316: an unmodelled element is ignored and counted.
#[test]
fn service_ports_unknown_elements_and_children_are_counted_not_fatal() {
    let xml = body(
        &format!("{SIX}<PoeConfig version=\"1.1\"><x>1</x></PoeConfig>\n<Foo/>\n").replace(
            "<enable>1</enable></HttpPort>",
            "<enable>1</enable><extra>1</extra></HttpPort>",
        ),
    );
    let got = parse_service_ports(&xml).unwrap();
    assert_eq!(got.entries.len(), 6);
    assert_eq!(got.unmodelled_elements, 2);
    assert_eq!(got.ignored_children, 1);
}

#[test]
fn service_ports_invalid_values_and_duplicates_are_typed_errors() {
    let one = |inner: &str| body(&format!("<HttpPort version=\"1.1\">{inner}</HttpPort>"));
    for port in ["65536", "-1", "abc", "", "99999999999"] {
        let r = parse_service_ports(&one(&format!("<httpPort>{port}</httpPort>")));
        assert_eq!(
            r.unwrap_err(),
            BodyError::InvalidValue("httpPort"),
            "{port:?}"
        );
    }
    for en in ["2", "yes", ""] {
        let r = parse_service_ports(&one(&format!("<enable>{en}</enable>")));
        assert_eq!(r.unwrap_err(), BodyError::InvalidValue("enable"), "{en:?}");
    }
    assert_eq!(
        parse_service_ports(&one("<httpPort>1</httpPort><httpPort>2</httpPort>")).unwrap_err(),
        BodyError::DuplicateElement("httpPort")
    );
    assert_eq!(
        parse_service_ports(&one("<enable>1</enable><enable>0</enable>")).unwrap_err(),
        BodyError::DuplicateElement("enable")
    );
    let twice = body(
        "<HttpPort><httpPort>1</httpPort></HttpPort><HttpPort><httpPort>2</httpPort></HttpPort>",
    );
    assert_eq!(
        parse_service_ports(&twice).unwrap_err(),
        BodyError::DuplicateElement("HttpPort")
    );
    // The edges of u16 are accepted.
    for (text, want) in [("0", 0_u16), ("65535", 65535)] {
        let got = parse_service_ports(&one(&format!("<httpPort>{text}</httpPort>"))).unwrap();
        assert_eq!(got.entries[0].port, Some(want));
    }
}

// Note 7.5: both forms and the refusals.
#[test]
fn set_ports_forms_and_refusals() {
    let entry = |service, port, enable| ServiceEntry {
        service,
        port,
        enable,
    };
    let whole = set_ports_body(
        &entry(ServiceKind::Rtsp, Some(554), Some(true)),
        SetPortsForm::WholeElement,
    )
    .unwrap();
    assert_eq!(
        String::from_utf8(whole.clone()).unwrap(),
        "<?xml version=\"1.0\" encoding=\"UTF-8\" ?>\n<body>\n<RtspPort version=\"1.1\">\n<rtspPort>554</rtspPort>\n<enable>1</enable>\n</RtspPort>\n</body>\n"
    );
    let only = set_ports_body(
        &entry(ServiceKind::Onvif, Some(8000), Some(false)),
        SetPortsForm::EnableOnly,
    )
    .unwrap();
    assert_eq!(
        String::from_utf8(only).unwrap(),
        "<?xml version=\"1.0\" encoding=\"UTF-8\" ?>\n<body>\n<OnvifPort version=\"1.1\">\n<enable>0</enable>\n</OnvifPort>\n</body>\n"
    );
    // Round trip: what is written reads back as the same entry.
    let back = parse_service_ports(&whole).unwrap();
    assert_eq!(
        back.entries,
        vec![entry(ServiceKind::Rtsp, Some(554), Some(true))]
    );
    for form in [SetPortsForm::WholeElement, SetPortsForm::EnableOnly] {
        assert_eq!(
            set_ports_body(&entry(ServiceKind::Server, Some(9000), Some(true)), form).unwrap_err(),
            BodyError::ServerPortNotWritable
        );
        assert_eq!(
            set_ports_body(&entry(ServiceKind::Http, Some(80), None), form).unwrap_err(),
            BodyError::NothingToWrite("enable")
        );
    }
    assert_eq!(
        set_ports_body(
            &entry(ServiceKind::Http, None, Some(true)),
            SetPortsForm::WholeElement
        )
        .unwrap_err(),
        BodyError::NothingToWrite("port")
    );
    assert!(
        set_ports_body(
            &entry(ServiceKind::Http, None, Some(true)),
            SetPortsForm::EnableOnly
        )
        .is_ok()
    );
}

// Note 6.1 step 2: nonce validation table.
#[test]
fn nonce_table() {
    for ok in [
        "WLTESTNONCE00001",
        "0-AbCdEf0123456789abcde",
        "a",
        &"x".repeat(64),
        "a-b_c.d=e",
    ] {
        assert!(Nonce::new(ok).is_ok(), "{ok}");
    }
    for bad in [
        "",
        &"x".repeat(65),
        "a b",
        "a<b",
        "a>b",
        "a&b",
        "a\nb",
        "a\0b",
        "\u{e9}t\u{e9}",
        "a\u{7f}",
    ] {
        assert_eq!(
            Nonce::new(bad).unwrap_err(),
            BodyError::InvalidNonce,
            "{bad:?}"
        );
    }
}

#[test]
fn nonce_reply_is_read_and_a_bad_one_is_refused_before_use() {
    let xml = |nonce: &str| {
        format!("<?xml version=\"1.0\" encoding=\"UTF-8\" ?>\n<body>\n<Encryption version=\"1.1\">\n<type>md5</type>\n<nonce>{nonce}</nonce>\n</Encryption>\n</body>\n").into_bytes()
    };
    assert!(parse_nonce_reply(&xml("WLTESTNONCE00001")).is_ok());
    assert_eq!(
        parse_nonce_reply(&xml("")).unwrap_err(),
        BodyError::InvalidNonce
    );
    assert_eq!(
        parse_nonce_reply(&xml("a b")).unwrap_err(),
        BodyError::InvalidNonce
    );
    assert_eq!(
        parse_nonce_reply(&xml("a&amp;b")).unwrap_err(),
        BodyError::InvalidNonce
    );
    assert_eq!(
        parse_nonce_reply(&body("<DeviceInfo/>")).unwrap_err(),
        BodyError::MissingElement("Encryption")
    );
    assert_eq!(
        parse_nonce_reply(&body("<Encryption><type>md5</type></Encryption>")).unwrap_err(),
        BodyError::MissingElement("nonce")
    );
}

#[test]
fn login_reply_extension_and_link_type() {
    let r = parse_login_reply(&body(
        "<DeviceInfo version=\"1.1\"><x>1</x></DeviceInfo>\n<StreamInfoList/>\n",
    ))
    .unwrap();
    assert_eq!((r.has_device_info, r.ignored_elements), (true, 1));
    assert!(!parse_login_reply(&body("")).unwrap().has_device_info);

    let ext = |inner: &str| {
        format!("<?xml version=\"1.0\" encoding=\"UTF-8\" ?>\n<Extension version=\"1.1\">\n{inner}</Extension>\n").into_bytes()
    };
    assert!(
        parse_extension(&ext("<binaryData>1</binaryData>\n"))
            .unwrap()
            .binary_data
    );
    assert!(
        parse_extension(&ext("<binaryData> 1 </binaryData>\n"))
            .unwrap()
            .binary_data
    );
    assert!(
        !parse_extension(&ext("<binaryData>0</binaryData>\n"))
            .unwrap()
            .binary_data
    );
    let e = parse_extension(&ext("<channelId>0</channelId>\n<userName>u</userName>\n")).unwrap();
    assert_eq!((e.binary_data, e.ignored_elements), (false, 2));
    assert_eq!(
        parse_extension(&body("")).unwrap_err(),
        BodyError::WrongRoot {
            expected: "Extension"
        }
    );

    let lt = parse_link_type(&body(
        "<LinkType version=\"1.1\"><type>LAN</type></LinkType>",
    ))
    .unwrap();
    assert_eq!(lt.link_type.as_deref(), Some("LAN"));
    assert_eq!(parse_link_type(&body("")).unwrap().link_type, None);
}

// ADR 0012 5.1 limits, each at -1, exact and +1.
#[test]
fn xml_limits_at_minus_one_exact_and_plus_one() {
    let parse = |b: &[u8]| parse_alarm_events(b).map(|_| ());
    // Depth: body is depth 1; a chain of nested <a> adds one each.
    for (depth, ok) in [
        (MAX_DEPTH - 1, true),
        (MAX_DEPTH, true),
        (MAX_DEPTH + 1, false),
    ] {
        let inner = depth - 1;
        let xml = format!("{}{}", "<a>".repeat(inner), "</a>".repeat(inner));
        let r = parse(format!("<body>{xml}</body>").as_bytes());
        assert_eq!(r.is_ok(), ok, "depth {depth}");
        if !ok {
            assert_eq!(r.unwrap_err(), BodyError::Xml(XmlError::TooDeep));
        }
    }
    // Elements: body counts as one.
    for (n, ok) in [
        (MAX_ELEMENTS - 2, true),
        (MAX_ELEMENTS - 1, true),
        (MAX_ELEMENTS, false),
    ] {
        let r = parse(format!("<body>{}</body>", "<a/>".repeat(n)).as_bytes());
        assert_eq!(r.is_ok(), ok, "{} elements", n + 1);
        if !ok {
            assert_eq!(r.unwrap_err(), BodyError::Xml(XmlError::TooManyElements));
        }
    }
    for (n, ok) in [
        (MAX_TEXT_BYTES - 1, true),
        (MAX_TEXT_BYTES, true),
        (MAX_TEXT_BYTES + 1, false),
    ] {
        let r = parse(format!("<body><a>{}</a></body>", "x".repeat(n)).as_bytes());
        assert_eq!(r.is_ok(), ok, "text {n}");
        if !ok {
            assert_eq!(r.unwrap_err(), BodyError::Xml(XmlError::TextTooLong));
        }
    }
    for (n, ok) in [
        (MAX_ATTR_BYTES - 1, true),
        (MAX_ATTR_BYTES, true),
        (MAX_ATTR_BYTES + 1, false),
    ] {
        let r = parse(format!("<body a=\"{}\"/>", "x".repeat(n)).as_bytes());
        assert_eq!(r.is_ok(), ok, "attribute {n}");
        if !ok {
            assert_eq!(r.unwrap_err(), BodyError::Xml(XmlError::AttributeTooLong));
        }
    }
}

#[test]
fn xml_refuses_doctype_custom_entities_other_encodings_and_junk() {
    let cases: Vec<(&str, &str)> = vec![
        (
            "doctype",
            "<?xml version=\"1.0\"?><!DOCTYPE body [<!ENTITY x \"y\">]><body>&x;</body>",
        ),
        ("custom entity", "<body>&x;</body>"),
        ("second root", "<body/><body/>"),
        ("text outside root", "x<body/>"),
        ("unclosed", "<body><a>"),
        ("bad char ref", "<body>&#0;</body>"),
        ("late declaration", "<body/><?xml version=\"1.0\"?>"),
    ];
    for (name, xml) in cases {
        assert!(parse_alarm_events(xml.as_bytes()).is_err(), "{name}");
    }
    assert_eq!(
        parse_alarm_events(b"<!DOCTYPE body><body/>").unwrap_err(),
        BodyError::Xml(XmlError::DocType)
    );
    assert_eq!(
        parse_alarm_events(b"<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?><body/>").unwrap_err(),
        BodyError::Xml(XmlError::UnsupportedEncoding)
    );
    // The five predefined entities and numeric references resolve.
    let ok = body(&event(
        "<channelId>0</channelId><status>a&amp;b&#x41;&lt;</status>",
    ));
    let got = parse_alarm_events(&ok).unwrap();
    assert_eq!(
        got.events[0].status,
        vec![StatusToken::Other("a&bA<".to_owned())]
    );
    // Without a declaration, with CDATA and with a comment.
    assert!(parse_alarm_events(b"<body><!-- c --><AlarmEventList/></body>").is_ok());
}
