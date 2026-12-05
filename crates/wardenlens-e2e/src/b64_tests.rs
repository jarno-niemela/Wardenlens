//! Unit tests of `b64`: the RFC 4648 vectors, every length, and each way a text can be damaged.

use super::*;

const VECTORS: [(&str, &[u8]); 7] = [
    ("", b""),
    ("Zg==", b"f"),
    ("Zm8=", b"fo"),
    ("Zm9v", b"foo"),
    ("Zm9vYg==", b"foob"),
    ("Zm9vYmE=", b"fooba"),
    ("Zm9vYmFy", b"foobar"),
];

#[test]
fn the_rfc_vectors_decode() {
    for (text, bytes) in VECTORS {
        assert_eq!(decode(text).unwrap(), bytes, "{text:?}");
    }
}

#[test]
fn every_byte_value_survives_the_alphabet() {
    // 0..=255 in groups of three covers all 64 symbols, including `+` and `/`.
    let all: Vec<u8> = (0..=255).collect();
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for chunk in all.chunks(3) {
        let mut acc = 0u32;
        for (i, b) in chunk.iter().enumerate() {
            acc |= u32::from(*b) << (16 - 8 * i);
        }
        for i in 0..4 {
            if i <= chunk.len() {
                let index = usize::try_from((acc >> (18 - 6 * i)) & 63).unwrap();
                text.push(char::from(alphabet[index]));
            } else {
                text.push('=');
            }
        }
    }
    assert!(text.contains('+') && text.contains('/'));
    assert_eq!(decode(&text).unwrap(), all);
}

#[test]
fn a_length_that_is_not_a_multiple_of_four_is_refused() {
    for text in ["Z", "Zg", "Zg=", "Zm9vY", "Zm9vYg="] {
        assert_eq!(decode(text), Err(B64Error::Length(text.len())), "{text:?}");
    }
}

#[test]
fn a_byte_outside_the_alphabet_is_refused_at_its_offset() {
    for (text, at) in [
        ("Zm9v\n", None),
        ("Zm 9", Some(2)),
        ("Zm9-", Some(3)),
        ("Zm9_", Some(3)),
        ("\u{e9}9v", Some(0)),
        ("Zm9vZm9\u{0}", Some(7)),
        ("Zm9vZ\tg=", Some(5)),
    ] {
        match (decode(text), at) {
            (Err(B64Error::Byte(got)), Some(want)) => assert_eq!(got, want, "{text:?}"),
            (Err(B64Error::Length(_)), None) => {}
            (other, _) => panic!("{text:?}: {other:?}"),
        }
    }
}

#[test]
fn padding_anywhere_but_the_end_or_in_excess_is_refused() {
    for text in [
        "====", "Z===", "=m9v", "Zm=v", "Zg==Zm9v", "Zm9=Zm9v", "Zm9vZ===", "Zg=A", "Zm9vZg=a",
    ] {
        assert!(
            matches!(decode(text), Err(B64Error::Padding(_))),
            "{text:?}: {:?}",
            decode(text)
        );
    }
}

#[test]
fn unused_bits_under_padding_must_be_zero() {
    // `Zh==` is `f` with a stray low bit; `Zm9=` is fine but `Zm+=` has stray bits.
    assert_eq!(decode("Zh=="), Err(B64Error::Padding(0)));
    assert_eq!(decode("Zm+="), Err(B64Error::Padding(0)));
    assert_eq!(decode("Zm8=").unwrap(), b"fo");
}

#[test]
fn a_fault_in_a_later_group_names_its_offset() {
    assert_eq!(decode("Zm9vZm9-"), Err(B64Error::Byte(7)));
    assert_eq!(decode("Zm9vZ==="), Err(B64Error::Padding(4)));
}

#[test]
fn the_messages_name_the_fault() {
    assert!(B64Error::Length(5).to_string().contains("multiple of 4"));
    assert!(B64Error::Byte(3).to_string().contains("offset 3"));
    assert!(B64Error::Padding(4).to_string().contains("padding"));
}
