//! Adversary round 3 of #470: every `Cf` and `Default_Ignorable_Code_Point` character of Unicode 16, range by
//! range (the first and the last of each range), must be escaped in a failure message.

use super::*;

const CF_AND_DI: &[(u32, u32)] = &[
    (0x00AD, 0x00AD),
    (0x034F, 0x034F),
    (0x0600, 0x0605),
    (0x061C, 0x061C),
    (0x06DD, 0x06DD),
    (0x070F, 0x070F),
    (0x0890, 0x0891),
    (0x08E2, 0x08E2),
    (0x115F, 0x1160),
    (0x17B4, 0x17B5),
    (0x180B, 0x180F),
    (0x200B, 0x200F),
    (0x2028, 0x202E),
    (0x2060, 0x206F),
    (0x3164, 0x3164),
    (0xFE00, 0xFE0F),
    (0xFEFF, 0xFEFF),
    (0xFFA0, 0xFFA0),
    (0xFFF0, 0xFFFB),
    (0x110BD, 0x110BD),
    (0x110CD, 0x110CD),
    (0x13430, 0x1343F),
    (0x1BCA0, 0x1BCA3),
    (0x1D173, 0x1D17A),
    (0xE0000, 0xE0FFF),
];

#[test]
fn adv470r3_every_cf_and_default_ignorable_character_is_escaped_in_a_failure_message() {
    for &(lo, hi) in CF_AND_DI {
        for cp in lo..=hi {
            let Some(c) = char::from_u32(cp) else {
                continue;
            };
            let shown = Violation::BlockedRequest {
                url: peer_text(&format!("a{c}b")),
                reason: "r".to_owned(),
            }
            .to_string();
            assert!(
                !shown.contains(c),
                "U+{cp:04X} reached the failure message raw: {shown:?}"
            );
        }
    }
}

/// The cut is made before the escape, so a text of exactly the cap is kept whole and one more character
/// adds the marker, whatever the escapes make of it.
#[test]
fn adv470r3_the_cap_counts_characters_of_the_peer_text_not_of_its_escaped_form() {
    let exact: String = "\u{202E}".repeat(TEXT_CAP);
    let shown = peer_text(&exact);
    assert!(!shown.ends_with("..."), "{shown:?}");
    assert!(!shown.contains('\u{202E}'));
    let over = format!("{exact}x");
    assert!(peer_text(&over).ends_with("..."));
}
