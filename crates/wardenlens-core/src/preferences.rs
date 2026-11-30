//! Per-user UI preferences (ADR 0009 section 2.7, `users.preferences`).
//!
//! A value is always in range: [`UiPreferences::new`] refuses anything else and so does
//! deserialisation, so a stored or submitted document cannot hold a value the UI never offers.
//! A missing field is its default; an unknown field is an error.

use std::fmt;

use serde::{Deserialize, Serialize};

/// The most bytes of the stored document (the schema's `CHECK`, ADR 0009 section 2.7).
pub const PREFERENCES_MAX_BYTES: usize = 2048;

/// The inclusive range of [`UiPreferences::grid_max`].
pub const GRID_MAX_RANGE: (u8, u8) = (1, 16);
/// The inclusive range of [`UiPreferences::tile_min_width`] in CSS pixels.
pub const TILE_MIN_WIDTH_RANGE: (u16, u16) = (160, 1280);
/// The inclusive range of [`UiPreferences::tile_min_height`] in CSS pixels.
pub const TILE_MIN_HEIGHT_RANGE: (u16, u16) = (90, 720);
/// The inclusive range of [`UiPreferences::recent_motion_minutes`].
pub const RECENT_MOTION_MINUTES_RANGE: (u16, u16) = (1, 120);
/// The inclusive range of [`UiPreferences::recap_speed`] (a multiple of real time).
pub const RECAP_SPEED_RANGE: (u8, u8) = (1, 8);

const DEFAULT_GRID_MAX: u8 = 8;
const DEFAULT_TILE_MIN_WIDTH: u16 = 320;
const DEFAULT_TILE_MIN_HEIGHT: u16 = 180;
const DEFAULT_RECENT_MOTION_MINUTES: u16 = 10;
const DEFAULT_RECAP_SPEED: u8 = 2;

/// A preference was out of range. Each variant names the field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidPreferences {
    /// `grid_max` outside [`GRID_MAX_RANGE`].
    GridMax,
    /// `tile_min_width` outside [`TILE_MIN_WIDTH_RANGE`].
    TileMinWidth,
    /// `tile_min_height` outside [`TILE_MIN_HEIGHT_RANGE`].
    TileMinHeight,
    /// `recent_motion_minutes` outside [`RECENT_MOTION_MINUTES_RANGE`].
    RecentMotionMinutes,
    /// `recap_speed` outside [`RECAP_SPEED_RANGE`].
    RecapSpeed,
}

impl fmt::Display for InvalidPreferences {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (field, lo, hi) = match self {
            Self::GridMax => (
                "grid_max",
                u16::from(GRID_MAX_RANGE.0),
                u16::from(GRID_MAX_RANGE.1),
            ),
            Self::TileMinWidth => (
                "tile_min_width",
                TILE_MIN_WIDTH_RANGE.0,
                TILE_MIN_WIDTH_RANGE.1,
            ),
            Self::TileMinHeight => (
                "tile_min_height",
                TILE_MIN_HEIGHT_RANGE.0,
                TILE_MIN_HEIGHT_RANGE.1,
            ),
            Self::RecentMotionMinutes => (
                "recent_motion_minutes",
                RECENT_MOTION_MINUTES_RANGE.0,
                RECENT_MOTION_MINUTES_RANGE.1,
            ),
            Self::RecapSpeed => (
                "recap_speed",
                u16::from(RECAP_SPEED_RANGE.0),
                u16::from(RECAP_SPEED_RANGE.1),
            ),
        };
        write!(f, "{field} must be {lo} to {hi}")
    }
}

impl std::error::Error for InvalidPreferences {}

/// A user's UI preferences. Defaults: at most 8 tiles in the grid, tiles at least 320x180 CSS
/// pixels, "recent motion" looks back 10 minutes, recap plays at 2x.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawPreferences")]
pub struct UiPreferences {
    grid_max: u8,
    tile_min_width: u16,
    tile_min_height: u16,
    recent_motion_minutes: u16,
    recap_speed: u8,
}

/// The wire shape: a map only (a positional sequence is refused), unknown and duplicate keys
/// refused, a missing key its default.
struct RawPreferences {
    grid_max: u8,
    tile_min_width: u16,
    tile_min_height: u16,
    recent_motion_minutes: u16,
    recap_speed: u8,
}

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "snake_case")]
enum Field {
    GridMax,
    TileMinWidth,
    TileMinHeight,
    RecentMotionMinutes,
    RecapSpeed,
}

struct RawVisitor;

impl<'de> serde::de::Visitor<'de> for RawVisitor {
    type Value = RawPreferences;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a map of preferences")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(
        self,
        mut map: A,
    ) -> Result<RawPreferences, A::Error> {
        use serde::de::Error;
        let mut raw = RawPreferences::default();
        let mut seen = [false; 5];
        while let Some(field) = map.next_key::<Field>()? {
            let slot = match field {
                Field::GridMax => 0,
                Field::TileMinWidth => 1,
                Field::TileMinHeight => 2,
                Field::RecentMotionMinutes => 3,
                Field::RecapSpeed => 4,
            };
            if seen.get(slot).copied().unwrap_or(true) {
                return Err(A::Error::custom("duplicate preference"));
            }
            if let Some(flag) = seen.get_mut(slot) {
                *flag = true;
            }
            match field {
                Field::GridMax => raw.grid_max = map.next_value()?,
                Field::TileMinWidth => raw.tile_min_width = map.next_value()?,
                Field::TileMinHeight => raw.tile_min_height = map.next_value()?,
                Field::RecentMotionMinutes => raw.recent_motion_minutes = map.next_value()?,
                Field::RecapSpeed => raw.recap_speed = map.next_value()?,
            }
        }
        Ok(raw)
    }
}

impl<'de> Deserialize<'de> for RawPreferences {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_map(RawVisitor)
    }
}

impl Default for RawPreferences {
    fn default() -> Self {
        let d = UiPreferences::default();
        Self {
            grid_max: d.grid_max,
            tile_min_width: d.tile_min_width,
            tile_min_height: d.tile_min_height,
            recent_motion_minutes: d.recent_motion_minutes,
            recap_speed: d.recap_speed,
        }
    }
}

impl TryFrom<RawPreferences> for UiPreferences {
    type Error = InvalidPreferences;

    fn try_from(r: RawPreferences) -> Result<Self, Self::Error> {
        Self::new(
            r.grid_max,
            r.tile_min_width,
            r.tile_min_height,
            r.recent_motion_minutes,
            r.recap_speed,
        )
    }
}

impl Default for UiPreferences {
    fn default() -> Self {
        Self {
            grid_max: DEFAULT_GRID_MAX,
            tile_min_width: DEFAULT_TILE_MIN_WIDTH,
            tile_min_height: DEFAULT_TILE_MIN_HEIGHT,
            recent_motion_minutes: DEFAULT_RECENT_MOTION_MINUTES,
            recap_speed: DEFAULT_RECAP_SPEED,
        }
    }
}

impl UiPreferences {
    /// Builds preferences, refusing the first field out of range (checked in field order).
    ///
    /// # Errors
    /// [`InvalidPreferences`] naming the field.
    pub fn new(
        grid_max: u8,
        tile_min_width: u16,
        tile_min_height: u16,
        recent_motion_minutes: u16,
        recap_speed: u8,
    ) -> Result<Self, InvalidPreferences> {
        if !(GRID_MAX_RANGE.0..=GRID_MAX_RANGE.1).contains(&grid_max) {
            return Err(InvalidPreferences::GridMax);
        }
        if !(TILE_MIN_WIDTH_RANGE.0..=TILE_MIN_WIDTH_RANGE.1).contains(&tile_min_width) {
            return Err(InvalidPreferences::TileMinWidth);
        }
        if !(TILE_MIN_HEIGHT_RANGE.0..=TILE_MIN_HEIGHT_RANGE.1).contains(&tile_min_height) {
            return Err(InvalidPreferences::TileMinHeight);
        }
        if !(RECENT_MOTION_MINUTES_RANGE.0..=RECENT_MOTION_MINUTES_RANGE.1)
            .contains(&recent_motion_minutes)
        {
            return Err(InvalidPreferences::RecentMotionMinutes);
        }
        if !(RECAP_SPEED_RANGE.0..=RECAP_SPEED_RANGE.1).contains(&recap_speed) {
            return Err(InvalidPreferences::RecapSpeed);
        }
        Ok(Self {
            grid_max,
            tile_min_width,
            tile_min_height,
            recent_motion_minutes,
            recap_speed,
        })
    }

    /// The most tiles in the live grid.
    #[must_use]
    pub const fn grid_max(&self) -> u8 {
        self.grid_max
    }

    /// The narrowest a tile may be, in CSS pixels.
    #[must_use]
    pub const fn tile_min_width(&self) -> u16 {
        self.tile_min_width
    }

    /// The shortest a tile may be, in CSS pixels.
    #[must_use]
    pub const fn tile_min_height(&self) -> u16 {
        self.tile_min_height
    }

    /// How far back "recent motion" looks, in minutes.
    #[must_use]
    pub const fn recent_motion_minutes(&self) -> u16 {
        self.recent_motion_minutes
    }

    /// The recap playback speed, a multiple of real time.
    #[must_use]
    pub const fn recap_speed(&self) -> u8 {
        self.recap_speed
    }
}

#[cfg(test)]
mod tests;
