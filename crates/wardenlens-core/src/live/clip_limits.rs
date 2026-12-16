//! [`ClipLimits`]: the clip caps of ADR 0008 section 10, validated once.
//!
//! | key | default | range |
//! |---|---|---|
//! | `clip.max_span_secs` | 300 | 10-900 |
//! | `clip.max_bytes` | 512 MiB | 16 MiB-2 GiB |
//! | `clip.max_fragments` | 20000 | 1000-100000 |
//! | `recap.max_secs` | 30 | 5-120 |
//! | `recap.window_secs` | 600 | 60-3600 |
//!
//! The other `clip.*` keys (`clip.max_concurrent` and `_per_principal`) are permit classes and
//! live in [`LiveLimits`](super::LiveLimits) with the cap-sum invariant. The TOML wiring of these
//! three keys belongs to the ticket that wires clips into the service.

use super::limits::LimitsError;

const MIB: u64 = 1024 * 1024;

/// The caps on one clip: its time span, its output size and its fragment count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipLimits {
    span_secs: u32,
    bytes: u64,
    fragments: u32,
    recap_max_secs: u32,
    recap_window_secs: u32,
}

impl Default for ClipLimits {
    /// ADR 0008's defaults: 300 s, 512 MiB, 20000 fragments.
    fn default() -> Self {
        Self {
            span_secs: 300,
            bytes: 512 * MIB,
            fragments: 20_000,
            recap_max_secs: 30,
            recap_window_secs: 600,
        }
    }
}

impl ClipLimits {
    /// Validates the three caps, checking `clip.max_span_secs`, `clip.max_bytes` and
    /// `clip.max_fragments` in that order.
    ///
    /// # Errors
    /// [`LimitsError::OutOfRange`] naming the first key outside its range.
    pub fn new(
        max_span_secs: u32,
        max_bytes: u64,
        max_fragments: u32,
    ) -> Result<Self, LimitsError> {
        range("clip.max_span_secs", u64::from(max_span_secs), 10, 900)?;
        range("clip.max_bytes", max_bytes, 16 * MIB, 2048 * MIB)?;
        range(
            "clip.max_fragments",
            u64::from(max_fragments),
            1000,
            100_000,
        )?;
        Ok(Self {
            span_secs: max_span_secs,
            bytes: max_bytes,
            fragments: max_fragments,
            recap_max_secs: Self::default().recap_max_secs,
            recap_window_secs: Self::default().recap_window_secs,
        })
    }

    /// These caps with the recap's two bounds (ADR 0008 section 10), checking `recap.max_secs`
    /// then `recap.window_secs`.
    ///
    /// # Errors
    /// [`LimitsError::OutOfRange`] naming the first key outside its range.
    pub fn with_recap(self, max_secs: u32, window_secs: u32) -> Result<Self, LimitsError> {
        range("recap.max_secs", u64::from(max_secs), 5, 120)?;
        range("recap.window_secs", u64::from(window_secs), 60, 3600)?;
        Ok(Self {
            recap_max_secs: max_secs,
            recap_window_secs: window_secs,
            ..self
        })
    }

    /// `recap.max_secs`: the longest recap, seconds; the cap cuts the end.
    #[must_use]
    pub const fn recap_max_secs(&self) -> u32 {
        self.recap_max_secs
    }

    /// The longest a recap really is, seconds: `recap.max_secs`, and never past the clip span (`clip.max_span_secs`).
    /// The recap route cuts at this value and the capabilities document reports it, so the two cannot differ.
    #[must_use]
    pub const fn recap_cap_secs(&self) -> u32 {
        if self.recap_max_secs < self.span_secs {
            self.recap_max_secs
        } else {
            self.span_secs
        }
    }

    /// `recap.window_secs`: a recap considers events that ended within this many seconds of now.
    #[must_use]
    pub const fn recap_window_secs(&self) -> u32 {
        self.recap_window_secs
    }

    /// `clip.max_span_secs`: the longest requested range, seconds.
    #[must_use]
    pub const fn max_span_secs(&self) -> u32 {
        self.span_secs
    }

    /// `clip.max_bytes`: the largest clip, bytes.
    #[must_use]
    pub const fn max_bytes(&self) -> u64 {
        self.bytes
    }

    /// `clip.max_fragments`: the most fragments one clip may include.
    #[must_use]
    pub const fn max_fragments(&self) -> u32 {
        self.fragments
    }
}

fn range(key: &'static str, value: u64, min: u64, max: u64) -> Result<(), LimitsError> {
    if (min..=max).contains(&value) {
        Ok(())
    } else {
        Err(LimitsError::OutOfRange {
            key,
            value,
            min,
            max,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: (u32, u64, u32) = (300, 512 * MIB, 20_000);

    fn new(span: u32, bytes: u64, frags: u32) -> Result<ClipLimits, LimitsError> {
        ClipLimits::new(span, bytes, frags)
    }

    fn oor(key: &'static str, value: u64, min: u64, max: u64) -> LimitsError {
        LimitsError::OutOfRange {
            key,
            value,
            min,
            max,
        }
    }

    #[test]
    fn defaults_are_the_adr_values() {
        let l = ClipLimits::default();
        assert_eq!(l.max_span_secs(), 300);
        assert_eq!(l.max_bytes(), 536_870_912);
        assert_eq!(l.max_fragments(), 20_000);
        assert_eq!(Ok(l), new(D.0, D.1, D.2));
    }

    #[test]
    fn span_boundaries() {
        let k = "clip.max_span_secs";
        assert_eq!(new(10, D.1, D.2).map(|l| l.max_span_secs()), Ok(10));
        assert_eq!(new(900, D.1, D.2).map(|l| l.max_span_secs()), Ok(900));
        assert_eq!(new(9, D.1, D.2), Err(oor(k, 9, 10, 900)));
        assert_eq!(new(901, D.1, D.2), Err(oor(k, 901, 10, 900)));
        assert_eq!(new(0, D.1, D.2), Err(oor(k, 0, 10, 900)));
        assert_eq!(
            new(u32::MAX, D.1, D.2),
            Err(oor(k, u64::from(u32::MAX), 10, 900))
        );
    }

    #[test]
    fn bytes_boundaries() {
        let k = "clip.max_bytes";
        let (lo, hi) = (16 * MIB, 2048 * MIB);
        assert_eq!(new(D.0, lo, D.2).map(|l| l.max_bytes()), Ok(lo));
        assert_eq!(new(D.0, hi, D.2).map(|l| l.max_bytes()), Ok(hi));
        assert_eq!(new(D.0, lo - 1, D.2), Err(oor(k, lo - 1, lo, hi)));
        assert_eq!(new(D.0, hi + 1, D.2), Err(oor(k, hi + 1, lo, hi)));
        assert_eq!(new(D.0, u64::MAX, D.2), Err(oor(k, u64::MAX, lo, hi)));
    }

    #[test]
    fn fragments_boundaries() {
        let k = "clip.max_fragments";
        assert_eq!(new(D.0, D.1, 1000).map(|l| l.max_fragments()), Ok(1000));
        assert_eq!(
            new(D.0, D.1, 100_000).map(|l| l.max_fragments()),
            Ok(100_000)
        );
        assert_eq!(new(D.0, D.1, 999), Err(oor(k, 999, 1000, 100_000)));
        assert_eq!(new(D.0, D.1, 100_001), Err(oor(k, 100_001, 1000, 100_000)));
    }

    #[test]
    fn the_recap_cap_never_passes_the_clip_span() {
        // (span, recap max, effective cap): the span is below, equal to and above the recap cap.
        for (span, recap, want) in [
            (300, 30, 30),
            (10, 120, 10),
            (30, 30, 30),
            (29, 30, 29),
            (31, 30, 30),
        ] {
            let l = ClipLimits::new(span, D.1, D.2)
                .and_then(|l| l.with_recap(recap, 600))
                .map(|l| l.recap_cap_secs());
            assert_eq!(l, Ok(want), "span {span} recap {recap}");
        }
    }

    #[test]
    fn recap_defaults_and_bounds() {
        let d = ClipLimits::default();
        assert_eq!((d.recap_max_secs(), d.recap_window_secs()), (30, 600));
        assert_eq!(Ok(d), d.with_recap(30, 600));
        let ok = |m, w| {
            d.with_recap(m, w)
                .map(|l| (l.recap_max_secs(), l.recap_window_secs()))
        };
        assert_eq!(ok(5, 60), Ok((5, 60)));
        assert_eq!(ok(120, 3600), Ok((120, 3600)));
        assert_eq!(ok(4, 600), Err(oor("recap.max_secs", 4, 5, 120)));
        assert_eq!(ok(121, 600), Err(oor("recap.max_secs", 121, 5, 120)));
        assert_eq!(ok(30, 59), Err(oor("recap.window_secs", 59, 60, 3600)));
        assert_eq!(ok(30, 3601), Err(oor("recap.window_secs", 3601, 60, 3600)));
        // The first bad key is reported, and the other caps are kept.
        assert_eq!(ok(0, 0), Err(oor("recap.max_secs", 0, 5, 120)));
        let tight = ClipLimits::new(10, 16 * MIB, 1000)
            .unwrap()
            .with_recap(5, 60)
            .unwrap();
        assert_eq!(
            (
                tight.max_span_secs(),
                tight.max_bytes(),
                tight.max_fragments()
            ),
            (10, 16 * MIB, 1000)
        );
    }

    #[test]
    fn the_first_bad_key_is_reported() {
        assert_eq!(new(9, 1, 1), Err(oor("clip.max_span_secs", 9, 10, 900)));
        assert_eq!(
            new(300, 1, 1),
            Err(oor("clip.max_bytes", 1, 16 * MIB, 2048 * MIB))
        );
    }

    #[test]
    fn fragment_ceiling_is_the_parser_cap() {
        assert_eq!(
            u64::from(100_000u32),
            crate::mp4box::MAX_FRAGMENTS,
            "ADR 0008: the range tops out at the adoption parser's fragment cap"
        );
    }
}
