//! Adversary #580 r1: attacks on the source scan of `ToSchema` names. Each test feeds a source text that
//! rustfmt can produce (or that utoipa accepts) and expects the scan to agree with what utoipa does.

use utoipa::ToSchema;

use super::{duplicates, schema_names};

/// rustfmt (`max_width` 100) wraps a derive list longer than the line onto its own line, so the `#[derive(`
/// line no longer names `ToSchema`. This is rustfmt's real output for a ten-trait derive.
#[test]
fn adv_a_wrapped_derive_is_scanned() {
    let src = "#[derive(Debug, Serialize, ToSchema)]\npub(crate) struct TierDto {}\n\
               #[derive(\n    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToSchema,\n)]\n\
               pub(crate) enum TierDto {\n    Hot,\n}\n";
    assert_eq!(duplicates(&schema_names(src)), ["TierDto"]);
}

/// `pub(super)` is a visibility the scan does not strip: the item is missed and the next item swallowed.
#[test]
fn adv_a_pub_super_item_is_scanned() {
    let src = "#[derive(ToSchema)]\npub(super) struct TierDto {}\n\
               #[derive(ToSchema)]\npub(crate) enum TierDto { A }\n";
    assert_eq!(duplicates(&schema_names(src)), ["TierDto"]);
    let two = "#[derive(ToSchema)]\npub(super) struct A {}\n#[derive(ToSchema)]\nstruct B {}\n";
    assert_eq!(
        schema_names(two).keys().cloned().collect::<Vec<_>>(),
        ["A", "B"]
    );
}

/// utoipa names `#[schema(as = a::b::Other)]` "a.b.Other" (segments joined by '.'), not "Other".
#[derive(ToSchema)]
#[schema(as = a::b::Other)]
#[expect(dead_code, reason = "only its schema name is read")]
struct AdvRenamed {
    x: u8,
}

#[test]
fn adv_a_path_rename_uses_utoipas_dotted_name() {
    // Oracle: utoipa itself.
    assert_eq!(<AdvRenamed as ToSchema>::name(), "a.b.Other");
    let src = "#[derive(ToSchema)]\n#[schema(as = a::b::Other)]\nstruct AdvRenamed {}\n";
    assert_eq!(
        schema_names(src).keys().cloned().collect::<Vec<_>>(),
        ["a.b.Other"]
    );
}
