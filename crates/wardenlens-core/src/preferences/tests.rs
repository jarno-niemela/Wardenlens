use super::*;

/// Round trip through serde: `toml::Value` serialises (`try_from`) and deserialises (`try_into`).
fn round_trip(p: UiPreferences) -> Result<UiPreferences, toml::de::Error> {
    let v = toml::Value::try_from(p).expect("serialises");
    v.try_into()
}

fn parse(s: &str) -> Result<UiPreferences, toml::de::Error> {
    toml::from_str(s)
}

#[test]
fn defaults_are_the_plan_values() {
    let d = UiPreferences::default();
    assert_eq!(d.grid_max(), 8);
    assert_eq!(d.tile_min_width(), 320);
    assert_eq!(d.tile_min_height(), 180);
    assert_eq!(d.recent_motion_minutes(), 10);
    assert_eq!(d.recap_speed(), 2);
    assert_eq!(UiPreferences::new(8, 320, 180, 10, 2), Ok(d));
    // The empty document is the defaults. (The stored column is JSON, `'{}'` by default, ADR 0009
    // section 2.7; core has no JSON parser, so this parses the same shape as TOML.)
    assert_eq!(parse(""), Ok(d));
}

#[test]
fn every_default_is_inside_its_range() {
    let d = UiPreferences::default();
    assert!((GRID_MAX_RANGE.0..=GRID_MAX_RANGE.1).contains(&d.grid_max()));
    assert!((TILE_MIN_WIDTH_RANGE.0..=TILE_MIN_WIDTH_RANGE.1).contains(&d.tile_min_width()));
    assert!((TILE_MIN_HEIGHT_RANGE.0..=TILE_MIN_HEIGHT_RANGE.1).contains(&d.tile_min_height()));
    assert!(
        (RECENT_MOTION_MINUTES_RANGE.0..=RECENT_MOTION_MINUTES_RANGE.1)
            .contains(&d.recent_motion_minutes())
    );
    assert!((RECAP_SPEED_RANGE.0..=RECAP_SPEED_RANGE.1).contains(&d.recap_speed()));
}

/// Each field: the lowest and highest accepted value, one outside each, and the error names the
/// field (P5, P6). The other fields stay at their defaults.
#[test]
fn each_field_refuses_out_of_range_at_the_boundary() {
    use InvalidPreferences as E;
    type Case<'a> = (&'a dyn Fn(u32) -> Result<UiPreferences, E>, u32, u32, E);
    let d = UiPreferences::default();
    let with = |f: &dyn Fn(u32) -> Result<UiPreferences, E>, v: u32| f(v);
    let grid = |v: u32| {
        UiPreferences::new(
            u8::try_from(v).unwrap_or(u8::MAX),
            d.tile_min_width(),
            d.tile_min_height(),
            d.recent_motion_minutes(),
            d.recap_speed(),
        )
    };
    let wide = |v: u32| {
        UiPreferences::new(
            d.grid_max(),
            u16::try_from(v).unwrap_or(u16::MAX),
            d.tile_min_height(),
            d.recent_motion_minutes(),
            d.recap_speed(),
        )
    };
    let tall = |v: u32| {
        UiPreferences::new(
            d.grid_max(),
            d.tile_min_width(),
            u16::try_from(v).unwrap_or(u16::MAX),
            d.recent_motion_minutes(),
            d.recap_speed(),
        )
    };
    let minutes = |v: u32| {
        UiPreferences::new(
            d.grid_max(),
            d.tile_min_width(),
            d.tile_min_height(),
            u16::try_from(v).unwrap_or(u16::MAX),
            d.recap_speed(),
        )
    };
    let speed = |v: u32| {
        UiPreferences::new(
            d.grid_max(),
            d.tile_min_width(),
            d.tile_min_height(),
            d.recent_motion_minutes(),
            u8::try_from(v).unwrap_or(u8::MAX),
        )
    };
    let cases: [Case<'_>; 5] = [
        (&grid, 1, 16, E::GridMax),
        (&wide, 160, 1280, E::TileMinWidth),
        (&tall, 90, 720, E::TileMinHeight),
        (&minutes, 1, 120, E::RecentMotionMinutes),
        (&speed, 1, 8, E::RecapSpeed),
    ];
    for (f, lo, hi, err) in cases {
        assert!(with(f, lo).is_ok(), "{err:?} low");
        assert!(with(f, hi).is_ok(), "{err:?} high");
        assert_eq!(with(f, lo - 1), Err(err), "{err:?} below");
        assert_eq!(with(f, hi + 1), Err(err), "{err:?} above");
    }
    assert_eq!(grid(0), Err(E::GridMax));
    assert_eq!(speed(255), Err(E::RecapSpeed));
}

#[test]
fn error_messages_name_the_field_and_range() {
    use InvalidPreferences as E;
    for (e, field, range) in [
        (E::GridMax, "grid_max", "1 to 16"),
        (E::TileMinWidth, "tile_min_width", "160 to 1280"),
        (E::TileMinHeight, "tile_min_height", "90 to 720"),
        (E::RecentMotionMinutes, "recent_motion_minutes", "1 to 120"),
        (E::RecapSpeed, "recap_speed", "1 to 8"),
    ] {
        let m = e.to_string();
        assert!(m.contains(field) && m.contains(range), "{m}");
    }
}

#[test]
fn round_trips_through_serde() {
    for p in [
        UiPreferences::default(),
        UiPreferences::new(1, 160, 90, 1, 1).unwrap(),
        UiPreferences::new(16, 1280, 720, 120, 8).unwrap(),
        UiPreferences::new(4, 640, 360, 30, 4).unwrap(),
    ] {
        assert_eq!(round_trip(p).unwrap(), p);
    }
}

#[test]
fn deserialise_refuses_out_of_range_unknown_and_wrong_types() {
    assert!(parse("grid_max = 0").is_err());
    assert!(parse("grid_max = 17").is_err());
    assert!(parse("grid_max = 300").is_err());
    assert!(parse("grid_max = -1").is_err());
    assert!(parse("tile_min_width = 159").is_err());
    assert!(parse("tile_min_height = 721").is_err());
    assert!(parse("recent_motion_minutes = 0").is_err());
    assert!(parse("recap_speed = 9").is_err());
    assert!(parse("grid_max = \"8\"").is_err());
    assert!(parse("unknown = 1").is_err());
    assert!(parse("grid_max = 8\nextra = true").is_err());
}

#[test]
fn partial_documents_take_defaults_for_the_rest() {
    let p = parse("grid_max = 4").unwrap();
    assert_eq!(p.grid_max(), 4);
    assert_eq!(p.tile_min_width(), 320);
    assert_eq!(p.recap_speed(), 2);
    let p = parse("recap_speed = 8\nrecent_motion_minutes = 120").unwrap();
    assert_eq!(
        (p.recap_speed(), p.recent_motion_minutes(), p.grid_max()),
        (8, 120, 8)
    );
}

#[test]
fn stored_size_bound_is_the_schema_check() {
    assert_eq!(PREFERENCES_MAX_BYTES, 2048);
}

/// Only the documented map shape is accepted: a positional sequence is refused.
#[test]
fn a_positional_sequence_is_refused() {
    let seq = toml::Value::Array([8, 320, 180, 10, 2].map(toml::Value::from).to_vec());
    assert!(seq.try_into::<UiPreferences>().is_err());
    let seq = toml::Value::Array(Vec::new());
    assert!(seq.try_into::<UiPreferences>().is_err());
    // (The TOML parser itself refuses a duplicate key; the visitor's own guard is the next test.)
    assert!(parse("grid_max = 4\ngrid_max = 5").is_err(), "parser only");
}

/// The stored form is JSON, whose parsers pass duplicate keys through: the visitor is the guard.
#[test]
fn a_duplicate_key_is_refused_by_the_visitor() {
    use serde::Deserialize;
    use serde::de::value::{Error as VErr, MapDeserializer};
    let dup =
        MapDeserializer::<_, VErr>::new(vec![("grid_max", 4u8), ("grid_max", 5u8)].into_iter());
    assert!(UiPreferences::deserialize(dup).is_err());
    let dup_far = MapDeserializer::<_, VErr>::new(
        vec![("grid_max", 4u8), ("recap_speed", 2u8), ("grid_max", 4u8)].into_iter(),
    );
    assert!(UiPreferences::deserialize(dup_far).is_err());
    let ok = MapDeserializer::<_, VErr>::new(vec![("grid_max", 4u8)].into_iter());
    assert_eq!(UiPreferences::deserialize(ok).map(|p| p.grid_max()), Ok(4));
}
