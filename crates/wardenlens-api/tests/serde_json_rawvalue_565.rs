//! RUSTSEC-2026-0649 (#565): the locked `serde_json` validates a `RawValue` that is reached
//! through a `Value`/`Map` (the advisory's vector), so a lockfile downgrade fails here.
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};

const TOKEN: &str = "$serde_json::private::RawValue";

fn via_map(text: &str) -> Result<Box<RawValue>, serde_json::Error> {
    let mut m = Map::new();
    m.insert(TOKEN.to_owned(), Value::String(text.to_owned()));
    serde_json::from_value::<Box<RawValue>>(Value::Object(m))
}

#[test]
fn a_raw_value_from_a_map_cannot_carry_more_than_one_json_value() {
    for bad in [
        "4, \"recap_speed\": 9",
        "4 5",
        "",
        " 4",
        "4 ",
        "{",
        "[1,",
        "nul",
        "{\"$serde_json::private::RawValue\":\"4\"}",
    ] {
        assert!(via_map(bad).is_err(), "{bad:?} was accepted");
    }
}

/// 1.0.157 refuses the marker map outright, even around one valid value.
#[test]
fn a_raw_value_from_a_map_is_refused_even_for_one_valid_value() {
    for one in ["4", "-1", "null", "1e400", "[1,2]", "\"x\""] {
        assert!(via_map(one).is_err(), "{one:?} was accepted");
    }
}

#[test]
fn a_raw_value_from_a_json_macro_value_is_validated_too() {
    let v = json!({ TOKEN: "1]" });
    assert!(serde_json::from_value::<Box<RawValue>>(v).is_err());
}
