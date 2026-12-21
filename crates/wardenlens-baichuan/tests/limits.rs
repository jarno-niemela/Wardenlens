//! Hostile frames (SEC-2, SEC-3; note 3.2, 3.5, 3.6, 9.5, 10): every refusal happens after the
//! header only, and no table row can make the reader ask for more than header plus cap.

#![expect(
    clippy::as_conversions,
    reason = "test code: bounded loop counters, small widening casts and helpers outside #[test]"
)]

use wardenlens_baichuan::{
    Frame, FrameParse, Header, HeaderError, HeaderParse, LONG_HEADER_LEN, LongClass,
    MAX_BODY_POST_LOGIN, MAX_BODY_PRE_LOGIN, Opened, Protection, SHORT_HEADER_LEN, Session,
    ShortClass, Stage, Tag, Variant, parse_frame, parse_frame_final, parse_header,
};

fn long(msg_id: u32, body_len: u32, payload_offset: u32) -> Vec<u8> {
    Header {
        msg_id,
        body_len,
        channel: 0,
        tag: Tag::default(),
        variant: Variant::Long {
            class: LongClass::Camera,
            status: 200,
            payload_offset,
        },
    }
    .to_bytes()
}

// Ticket criterion: a length over the cap, a truncated header and a bad magic are rejected
// before allocation. The buffer holds only the header, so no body could have been read.
#[test]
fn caps_at_minus_one_exact_and_plus_one_per_stage() {
    for (stage, cap) in [
        (Stage::PreLogin, MAX_BODY_PRE_LOGIN),
        (Stage::PostLogin, MAX_BODY_POST_LOGIN),
    ] {
        assert_eq!(stage.max_body(), cap);
        for (len, ok) in [(cap - 1, true), (cap, true), (cap + 1, false)] {
            let buf = long(33, len, 0);
            let r = parse_frame(&buf, stage);
            if ok {
                let FrameParse::NeedMore { total } = r.unwrap() else {
                    panic!("need more")
                };
                assert_eq!(total, LONG_HEADER_LEN + len as usize);
            } else {
                assert_eq!(r.unwrap_err(), HeaderError::BodyTooLarge { len, max: cap });
            }
        }
        assert!(parse_frame(&long(33, u32::MAX, 0), stage).is_err());
    }
    // The stages differ: a body between the caps is accepted post-login and refused before.
    let mid = MAX_BODY_PRE_LOGIN + 1;
    assert!(parse_frame(&long(1, mid, 0), Stage::PreLogin).is_err());
    assert!(parse_frame(&long(1, mid, 0), Stage::PostLogin).is_ok());
    // The 20-byte classes apply the cap too.
    let short = Header {
        msg_id: 1,
        body_len: MAX_BODY_PRE_LOGIN + 1,
        channel: 0,
        tag: Tag::default(),
        variant: Variant::Short {
            class: ShortClass::NonceReply,
            level: 0x12,
            marker: 0xdd,
        },
    };
    assert!(matches!(
        parse_frame(&short.to_bytes(), Stage::PreLogin),
        Err(HeaderError::BodyTooLarge { .. })
    ));
}

// Note 3.1, 3.6, 9.5.
#[test]
fn bad_magic_is_refused_at_the_first_wrong_byte() {
    let good = long(1, 0, 0);
    let reversed = [0xa0, 0xcb, 0xed, 0x0f];
    for magic in [
        reversed,
        [0, 0, 0, 0],
        [0xf0, 0xde, 0xbc, 0x0b],
        [0xf1, 0xde, 0xbc, 0x0a],
        *b"HTTP",
    ] {
        let mut b = good.clone();
        b[..4].copy_from_slice(&magic);
        assert_eq!(
            parse_header(&b, Stage::PostLogin),
            Err(HeaderError::BadMagic),
            "{magic:02x?}"
        );
        // As soon as one wrong byte has arrived, not after 20.
        for n in 1..=4 {
            let first_wrong = magic.iter().zip(&good).position(|(a, b)| a != b).unwrap();
            let r = parse_header(&b[..n], Stage::PostLogin);
            if n > first_wrong {
                assert_eq!(r, Err(HeaderError::BadMagic), "{n} bytes of {magic:02x?}");
            } else {
                assert!(matches!(r, Ok(HeaderParse::NeedMore { .. })));
            }
        }
    }
}

// Note 3.2: only the four classes pass; the file-download class 82 64 and every other pair
// of bytes is refused. Enumerated over all 65,536 pairs.
#[test]
fn only_four_class_pairs_are_accepted() {
    let mut accepted = Vec::new();
    for hi in 0..=255_u8 {
        for lo in 0..=255_u8 {
            let mut b = long(1, 0, 0);
            b[18] = hi;
            b[19] = lo;
            match parse_header(&b, Stage::PostLogin) {
                Ok(HeaderParse::Complete(_)) => accepted.push([hi, lo]),
                Err(HeaderError::UnknownClass(c)) => assert_eq!(c, [hi, lo]),
                other => panic!("{hi:02x}{lo:02x}: {other:?}"),
            }
        }
    }
    assert_eq!(
        accepted,
        vec![[0x00, 0x00], [0x14, 0x64], [0x14, 0x65], [0x14, 0x66]]
    );
}

// Note 3.5: payload_offset above body_len is malformed (-1, exact, +1).
#[test]
fn payload_offset_is_checked_against_body_len() {
    for body_len in [0_u32, 1, 100] {
        let mut rows = vec![(body_len, true), (body_len + 1, false)];
        if body_len > 0 {
            rows.push((body_len - 1, true));
        }
        for (off, ok) in rows {
            let r = parse_header(&long(31, body_len, off), Stage::PostLogin);
            assert_eq!(r.is_ok(), ok, "body {body_len} offset {off}");
        }
        assert_eq!(
            parse_header(&long(31, body_len, body_len + 1), Stage::PostLogin),
            Err(HeaderError::PayloadOffsetBeyondBody {
                offset: body_len + 1,
                body_len
            })
        );
    }
    assert!(parse_header(&long(31, 5, u32::MAX), Stage::PostLogin).is_err());
}

// Every prefix of a valid frame asks for more, with the exact total; nothing over-reads.
#[test]
fn every_truncation_asks_for_more_and_never_over_reads() {
    for variant in [
        Variant::Short {
            class: ShortClass::NonceReply,
            level: 0x12,
            marker: 0xdd,
        },
        Variant::Long {
            class: LongClass::Camera,
            status: 200,
            payload_offset: 3,
        },
    ] {
        let h = Header {
            msg_id: 33,
            body_len: 10,
            channel: 1,
            tag: Tag::default(),
            variant,
        };
        let mut full = h.to_bytes();
        full.extend_from_slice(&[7; 10]);
        let total = full.len();
        for n in 0..total {
            match parse_frame(&full[..n], Stage::PostLogin).unwrap() {
                FrameParse::NeedMore { total: t } => {
                    assert!(t > n, "asks for more than it has: {t} <= {n}");
                    let header_len = h.header_len();
                    // Until the class is known the header length is 20.
                    assert!(
                        t == SHORT_HEADER_LEN.min(total) || t == header_len || t == total,
                        "n={n} t={t}"
                    );
                }
                FrameParse::Frame { .. } => panic!("a frame from {n} of {total} bytes"),
            }
            assert_eq!(
                parse_frame_final(&full[..n], Stage::PostLogin).unwrap_err(),
                HeaderError::Truncated {
                    have: n,
                    need: match parse_frame(&full[..n], Stage::PostLogin).unwrap() {
                        FrameParse::NeedMore { total } => total,
                        FrameParse::Frame { .. } => unreachable!(),
                    }
                }
            );
        }
        let FrameParse::Frame { consumed, .. } = parse_frame(&full, Stage::PostLogin).unwrap()
        else {
            panic!()
        };
        assert_eq!(consumed, total);
        // Trailing bytes of the next frame are not consumed.
        let mut two = full.clone();
        two.extend_from_slice(&full);
        let FrameParse::Frame { consumed, .. } = parse_frame(&two, Stage::PostLogin).unwrap()
        else {
            panic!()
        };
        assert_eq!(consumed, total);
    }
}

// Note 3.5: the split into extension and payload.
#[test]
fn extension_and_payload_split_at_payload_offset() {
    let mut buf = long(33, 8, 3);
    buf.extend_from_slice(b"EEEPPPPP");
    let FrameParse::Frame { frame, .. } = parse_frame(&buf, Stage::PostLogin).unwrap() else {
        panic!()
    };
    assert_eq!(
        (frame.extension, frame.payload),
        (&b"EEE"[..], &b"PPPPP"[..])
    );
    // payload_offset 0: no extension; = body_len: no payload.
    let mut buf = long(33, 4, 0);
    buf.extend_from_slice(b"PPPP");
    let FrameParse::Frame { frame, .. } = parse_frame(&buf, Stage::PostLogin).unwrap() else {
        panic!()
    };
    assert_eq!((frame.extension.len(), frame.payload.len()), (0, 4));
    let mut buf = long(33, 4, 4);
    buf.extend_from_slice(b"EEEE");
    let FrameParse::Frame { frame, .. } = parse_frame(&buf, Stage::PostLogin).unwrap() else {
        panic!()
    };
    assert_eq!((frame.extension.len(), frame.payload.len()), (4, 0));
    // A 20-byte header has no extension: the whole body is the payload.
    let mut buf = Header {
        msg_id: 1,
        body_len: 4,
        channel: 0,
        tag: Tag::default(),
        variant: Variant::Short {
            class: ShortClass::NonceReply,
            level: 1,
            marker: 0xdd,
        },
    }
    .to_bytes();
    buf.extend_from_slice(b"PPPP");
    let FrameParse::Frame { frame, .. } = parse_frame(&buf, Stage::PreLogin).unwrap() else {
        panic!()
    };
    assert_eq!((frame.extension.len(), frame.payload.len()), (0, 4));
}

// Note 10.1: an unknown id is framed, counted by the caller, and its body is never decrypted.
#[test]
fn unknown_ids_are_skipped_without_touching_the_body() {
    let session = Session::new(Protection::Aes); // no key: decrypting would fail
    for id in [0_u32, 3, 109, 145, 234, 252, 291, 464, 623, u32::MAX] {
        let mut buf = long(id, 6, 2);
        buf.extend_from_slice(b"\xff\x00garb\x01");
        let FrameParse::Frame { frame, .. } = parse_frame(&buf, Stage::PostLogin).unwrap() else {
            panic!()
        };
        assert_eq!(frame.open(&session).unwrap(), Opened::Skipped(id));
    }
    // A known id in the same state fails closed instead.
    let mut buf = long(33, 2, 0);
    buf.extend_from_slice(b"ab");
    let FrameParse::Frame { frame, .. } = parse_frame(&buf, Stage::PostLogin).unwrap() else {
        panic!()
    };
    assert!(frame.open(&session).is_err());
}

#[test]
fn an_empty_body_opens_without_a_key() {
    let session = Session::new(Protection::Aes);
    let buf = long(31, 0, 0);
    let FrameParse::Frame { frame, .. } = parse_frame(&buf, Stage::PostLogin).unwrap() else {
        panic!()
    };
    let Frame { .. } = frame;
    assert!(
        matches!(frame.open(&session).unwrap(), Opened::Body(b) if b.payload.is_empty() && b.extension.is_empty())
    );
}
