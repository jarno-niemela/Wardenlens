//! Synthetic vectors from `docs/protocols/baichuan.md` section 9, plus tables over the header
//! classes, the cipher choice and the typed bodies. Every vector names its note section.

#![expect(
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::unwrap_used,
    reason = "test code: bounded loop counters, small widening casts and helpers outside #[test]"
)]

use wardenlens_baichuan::{
    BodyCipher, CipherError, DEFAULT_REFUSAL_STATUSES, EncodeError, FrameParse, Header,
    Level03Policy, LoginStatus, LongClass, Nonce, Opened, Protection, Request, ServiceEntry,
    ServiceKind, Session, SetPortsForm, ShortClass, Stage, Tag, Variant, aes_key,
    classify_login_status, encode_request, parse_frame, password_digest, user_digest,
};

fn hex(s: &str) -> Vec<u8> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2).unwrap(), 16).unwrap())
        .collect()
}

const DECL: &[u8] = b"<?xml version=\"1.0\" encoding=\"UTF-8\" ?>";

// Note 9.2.
#[test]
fn xor_matches_the_note_vectors_for_every_listed_offset() {
    let table = [
        (0_u8, "2312442636490e9a6d5e552434"),
        (1, "100232360459887b5e4e233406"),
        (7, "c4275256207d181a8a6b435422"),
        (8, "2b1a4c2e3e41069265565d2c3c"),
        (250, "fa8ed8feee2593b2b4c2c9fcec"),
        (251, "8c9eeaee68c4a0a2c2d2fbec6a"),
        (255, "3cdfaaaed885e0e27293bbacda"),
    ];
    for (offset, want) in table {
        let c = BodyCipher::Xor { offset };
        assert_eq!(
            c.seal(b"<?xml version").unwrap(),
            hex(want),
            "offset {offset}"
        );
        assert_eq!(
            c.unseal(&hex(want)).unwrap(),
            b"<?xml version",
            "offset {offset}"
        );
    }
}

// Note 9.2, "segment restart".
#[test]
fn xor_segments_each_restart_the_key_index() {
    let offset = 3_u8;
    let ext = b"ABCDE";
    let payload = b"<body>";
    let session = Session::new(Protection::Xor);
    let cipher = session.cipher_for(31, offset).unwrap();
    let mut body = cipher.seal(ext).unwrap();
    body.extend(cipher.seal(payload).unwrap());
    // Independent expectation: the payload's first byte uses key index offset mod 8 (= 3,
    // key byte 0x4b), not (offset + 5) mod 8 (= 0, key byte 0x1f).
    assert_eq!(body[5], b'<' ^ 0x4b ^ offset);
    let h = Header {
        msg_id: 33,
        body_len: 11,
        channel: offset,
        tag: Tag::default(),
        variant: Variant::Long {
            class: LongClass::Camera,
            status: 200,
            payload_offset: 5,
        },
    };
    let mut buf = h.to_bytes();
    buf.extend(&body);
    let FrameParse::Frame { frame, consumed } = parse_frame(&buf, Stage::PostLogin).unwrap() else {
        panic!("frame expected");
    };
    assert_eq!(consumed, buf.len());
    let Opened::Body(open) = frame.open(&session).unwrap() else {
        panic!("body expected")
    };
    assert_eq!(open.extension, ext);
    assert_eq!(open.payload, payload);
}

// Note 9.3.
#[test]
fn digests_match_the_note_vectors() {
    let nonce = Nonce::new("WLTESTNONCE00001").unwrap();
    assert_eq!(
        user_digest("wl-user", &nonce).as_str(),
        "AE7F0D23E5E5FDEC992D3314E811878"
    );
    assert_eq!(
        password_digest("correct horse", &nonce).as_str(),
        "CE706F51978052652C54E9F3D00C92B"
    );
    assert_eq!(user_digest("wl-user", &nonce).as_str().len(), 31);
}

// Note 9.3 and 9.4: the key is checked through the ciphertext it makes.
#[test]
fn aes_key_and_cfb128_match_the_note_vector() {
    let nonce = Nonce::new("WLTESTNONCE00001").unwrap();
    let key = aes_key(&nonce, "correct horse");
    let want =
        hex("b9fd8a7c9b9b2b73138232d78b7d4798883cf64f1d5362c4e75367b6896f2090e8420e50ed1dbc");
    let sealed = BodyCipher::Aes(&key).seal(DECL).unwrap();
    assert_eq!(sealed.len(), 39);
    assert_eq!(sealed, want);
    assert_eq!(BodyCipher::Aes(&key).unseal(&want).unwrap(), DECL);
}

// Note 9.4: a fresh IV per segment.
#[test]
fn aes_restarts_from_the_iv_for_every_segment() {
    let nonce = Nonce::new("WLTESTNONCE00001").unwrap();
    let key = aes_key(&nonce, "correct horse");
    assert_eq!(
        BodyCipher::Aes(&key).seal(b"<body>").unwrap(),
        hex("b9a09d758e85")
    );
}

// Note 9.3 (empty password); expected bytes computed with `openssl enc -aes-128-cfb`
// from the key string C13D25FCDA981BE9 and the IV, independent of this crate.
#[test]
fn aes_key_with_an_empty_password_uses_nonce_and_hyphen_only() {
    let nonce = Nonce::new("WLTESTNONCE00001").unwrap();
    let key = aes_key(&nonce, "");
    let want =
        hex("ebbf3c7386097d94c2e2689ff8038bafd4d061f0f407ceb16d422048716e4eaf471e14e0dae9d4");
    assert_eq!(BodyCipher::Aes(&key).seal(DECL).unwrap(), want);
}

// Note 5.3, 9.5: AES decrypt after encrypt is the identity for every listed length.
#[test]
fn aes_round_trips_at_block_boundaries() {
    let key = aes_key(&Nonce::new("n0nce").unwrap(), "pw");
    for len in [0_usize, 1, 15, 16, 17, 31, 32, 33] {
        let plain: Vec<u8> = (0..len)
            .map(|i| u8::try_from(i * 7 % 251).unwrap())
            .collect();
        let c = BodyCipher::Aes(&key).seal(&plain).unwrap();
        assert_eq!(c.len(), len);
        if len > 0 {
            assert_ne!(c, plain);
        }
        assert_eq!(
            BodyCipher::Aes(&key).unseal(&c).unwrap(),
            plain,
            "len {len}"
        );
    }
}

// Note 9.1.
#[test]
fn requests_match_the_note_header_vectors() {
    let s = Session::new(Protection::Aes);
    let nonce = encode_request(
        &Request::NonceRequest { level: 0x12 },
        250,
        Tag::from_u24(0),
        &s,
    )
    .unwrap();
    assert_eq!(
        nonce,
        hex("f0debc0a 01000000 00000000 fa 00 0000 12dc 1465")
    );
    let sub = encode_request(&Request::Subscribe, 250, Tag::from_parts(0, 1), &s).unwrap();
    assert_eq!(
        sub,
        hex("f0debc0a 1f000000 00000000 fa 00 0100 0000 1464 00000000")
    );
}

// Note 3.2, 9.1: one header per class and variant, parse and write agree on the bytes.
#[test]
fn every_class_round_trips_with_status_and_offset_cases() {
    let mut cases = Vec::new();
    for class in [ShortClass::Legacy, ShortClass::NonceReply] {
        for (level, marker) in [(0x00, 0xdc), (0x12, 0xdc), (0x02, 0xdd), (0xff, 0x00)] {
            cases.push((
                Variant::Short {
                    class,
                    level,
                    marker,
                },
                0_u32,
            ));
        }
    }
    for class in [LongClass::Modern, LongClass::Camera] {
        for status in [0_u16, 200, 400, 401, 406, 65535] {
            for (body_len, payload_offset) in [(0_u32, 0_u32), (10, 0), (10, 4), (10, 10)] {
                cases.push((
                    Variant::Long {
                        class,
                        status,
                        payload_offset,
                    },
                    body_len,
                ));
            }
        }
    }
    for (variant, body_len) in cases {
        let h = Header {
            msg_id: 1234,
            body_len,
            channel: 251,
            tag: Tag([9, 8, 7]),
            variant,
        };
        let bytes = h.to_bytes();
        let want_len = match variant {
            Variant::Short { .. } => 20,
            Variant::Long { .. } => 24,
        };
        assert_eq!(bytes.len(), want_len);
        assert_eq!(h.header_len(), want_len);
        let mut buf = bytes.clone();
        buf.extend(std::iter::repeat_n(0_u8, body_len as usize));
        let FrameParse::Frame { frame, consumed } = parse_frame(&buf, Stage::PostLogin).unwrap()
        else {
            panic!("frame expected for {variant:?}");
        };
        assert_eq!(frame.header, h);
        assert_eq!(consumed, buf.len());
    }
}

// Note 3.3, Q1.
#[test]
fn tag_layouts_round_trip_both_conventions() {
    assert_eq!(Tag::from_parts(4, 0x0102).0, [4, 2, 1]);
    assert_eq!(Tag::from_parts(4, 0x0102).as_parts(), (4, 0x0102));
    assert_eq!(Tag::from_u24(0x0003_0201).0, [1, 2, 3]);
    assert_eq!(Tag::from_u24(0x0003_0201).as_u24(), 0x0003_0201);
    assert_eq!(
        Tag::from_u24(0x0100_0000).as_u24(),
        0,
        "24-bit counter wraps"
    );
}

// Note 5.3: login messages are never AES, even when AES was negotiated.
#[test]
fn cipher_choice_table_over_message_id_and_protection() {
    let key = || aes_key(&Nonce::new("n0nce").unwrap(), "pw");
    let ids = [1_u32, 2, 31, 33, 36, 37, 93, 109, 4_000_000_000];
    for id in ids {
        let s_none = Session::new(Protection::None);
        assert!(
            matches!(s_none.cipher_for(id, 5).unwrap(), BodyCipher::None),
            "id {id}"
        );
        let s_xor = Session::new(Protection::Xor);
        assert!(
            matches!(
                s_xor.cipher_for(id, 5).unwrap(),
                BodyCipher::Xor { offset: 5 }
            ),
            "id {id}"
        );
        let aes_session = Session::new(Protection::Aes).with_key(key());
        let c = aes_session.cipher_for(id, 5).unwrap();
        if id == 1 {
            assert!(matches!(c, BodyCipher::Xor { offset: 5 }), "login is XOR");
        } else {
            assert!(matches!(c, BodyCipher::Aes(_)), "id {id} is AES");
        }
    }
    // Without a key only the login message works.
    let nokey = Session::new(Protection::Aes);
    assert!(nokey.cipher_for(1, 0).is_ok());
    assert_eq!(
        nokey.cipher_for(33, 0).unwrap_err(),
        CipherError::AesKeyMissing(33)
    );
}

// Note 5.1.
#[test]
fn level_table_maps_every_byte_and_the_level_03_choice() {
    use Level03Policy::{Aes, Reject, Xor};
    for p in [Reject, Aes, Xor] {
        assert_eq!(Protection::from_level(0x00, p), Ok(Protection::None));
        assert_eq!(Protection::from_level(0x01, p), Ok(Protection::Xor));
        assert_eq!(Protection::from_level(0x02, p), Ok(Protection::Aes));
        assert_eq!(Protection::from_level(0x12, p), Ok(Protection::Aes));
        for other in (4_u8..=255).filter(|b| *b != 0x12) {
            assert!(
                Protection::from_level(other, p).is_err(),
                "level {other:#x}"
            );
        }
    }
    assert_eq!(
        Protection::from_level(0x03, Reject),
        Err(CipherError::UnsupportedLevel(3))
    );
    assert_eq!(Protection::from_level(0x03, Aes), Ok(Protection::Aes));
    assert_eq!(Protection::from_level(0x03, Xor), Ok(Protection::Xor));
}

// Note 3.4, Q4.
#[test]
fn login_status_table() {
    let refusal = DEFAULT_REFUSAL_STATUSES;
    assert_eq!(classify_login_status(200, &refusal), LoginStatus::Accepted);
    for s in [400_u16, 401, 406] {
        assert_eq!(classify_login_status(s, &refusal), LoginStatus::Refused(s));
    }
    for s in [0_u16, 201, 300, 404, 500] {
        assert_eq!(
            classify_login_status(s, &refusal),
            LoginStatus::Unexpected(s)
        );
    }
    // The choice is a parameter: with only 401 refused, 400 is unexpected.
    assert_eq!(
        classify_login_status(400, &[401]),
        LoginStatus::Unexpected(400)
    );
    assert_eq!(classify_login_status(200, &[200]), LoginStatus::Accepted);
}

// Note 6.1 step 3, 7.5, 7.7: what the requests carry.
#[test]
fn login_logout_and_set_ports_bodies_are_decryptable_and_exact() {
    let nonce = Nonce::new("WLTESTNONCE00001").unwrap();
    let session = Session::new(Protection::Aes).with_key(aes_key(&nonce, "correct horse"));
    let req = Request::Login {
        user: user_digest("wl-user", &nonce),
        password: password_digest("correct horse", &nonce),
    };
    let bytes = encode_request(&req, 250, Tag::from_u24(7), &session).unwrap();
    let FrameParse::Frame { frame, .. } = parse_frame(&bytes, Stage::PreLogin).unwrap() else {
        panic!()
    };
    assert_eq!(frame.header.msg_id, 1);
    assert_eq!(frame.extension.len(), 0);
    // Login is XOR even though AES was negotiated: decrypting with XOR gives the XML.
    let plain = BodyCipher::Xor { offset: 250 }
        .unseal(frame.payload)
        .unwrap();
    let want = "<?xml version=\"1.0\" encoding=\"UTF-8\" ?>\n<body>\n<LoginUser version=\"1.1\">\n\
<userName>AE7F0D23E5E5FDEC992D3314E811878</userName>\n<password>CE706F51978052652C54E9F3D00C92B</password>\n\
<userVer>1</userVer>\n</LoginUser>\n<LoginNet version=\"1.1\">\n<type>LAN</type>\n<udpPort>0</udpPort>\n</LoginNet>\n</body>\n";
    assert_eq!(String::from_utf8(plain).unwrap(), want);

    let out = encode_request(&Request::Logout, 250, Tag::default(), &session).unwrap();
    let FrameParse::Frame { frame, .. } = parse_frame(&out, Stage::PostLogin).unwrap() else {
        panic!()
    };
    assert_eq!(frame.header.msg_id, 2);
    let Opened::Body(b) = frame.open(&session).unwrap() else {
        panic!()
    };
    let text = String::from_utf8(b.payload).unwrap();
    assert!(text.contains("<userVer>1</userVer>"));
    assert!(
        !text.contains("userName") && !text.contains("password"),
        "{text}"
    );

    let entry = ServiceEntry {
        service: ServiceKind::Http,
        port: Some(80),
        enable: Some(false),
    };
    let set = encode_request(
        &Request::SetPorts {
            entry,
            form: SetPortsForm::WholeElement,
        },
        250,
        Tag::default(),
        &session,
    )
    .unwrap();
    let FrameParse::Frame { frame, .. } = parse_frame(&set, Stage::PostLogin).unwrap() else {
        panic!()
    };
    assert_eq!(frame.header.msg_id, 36);
    let Opened::Body(b) = frame.open(&session).unwrap() else {
        panic!()
    };
    assert_eq!(
        String::from_utf8(b.payload).unwrap(),
        "<?xml version=\"1.0\" encoding=\"UTF-8\" ?>\n<body>\n<HttpPort version=\"1.1\">\n\
<httpPort>80</httpPort>\n<enable>0</enable>\n</HttpPort>\n</body>\n"
    );
}

// Note 7.2, 7.4, 7.6: header-only requests carry no body whatever the cipher.
#[test]
fn header_only_requests_have_no_body_and_class_modern() {
    let s = Session::new(Protection::Aes); // no key: a header-only message never needs it
    for (req, id) in [
        (Request::Subscribe, 31_u32),
        (Request::GetPorts, 37),
        (Request::KeepAlive, 93),
    ] {
        let b = encode_request(&req, 0, Tag::default(), &s).unwrap();
        assert_eq!(b.len(), 24);
        assert_eq!(&b[4..8], &id.to_le_bytes());
        assert_eq!(&b[8..12], &[0, 0, 0, 0]);
        assert_eq!(&b[16..18], &[0, 0], "status 0 in every request");
        assert_eq!(&b[18..20], &[0x14, 0x64]);
        assert_eq!(&b[20..24], &[0, 0, 0, 0], "payload_offset 0");
    }
}

// ERR-6: a request that needs the AES key fails with the cause, not a silent XOR fallback.
#[test]
fn a_non_login_request_without_the_aes_key_names_the_missing_key() {
    let entry = ServiceEntry {
        service: ServiceKind::Rtsp,
        port: Some(554),
        enable: Some(true),
    };
    let req = Request::SetPorts {
        entry,
        form: SetPortsForm::WholeElement,
    };
    let err = encode_request(&req, 0, Tag::default(), &Session::new(Protection::Aes)).unwrap_err();
    assert_eq!(err, EncodeError::Cipher(CipherError::AesKeyMissing(36)));
}
