//! Live fragment writer (ADR 0008 sections 2 and 3): one `moof` + `mdat` per access unit, or
//! keyframes only for idle tiles. Pure bytes in, bytes out; built on [`Fragment`], no new box code.

use crate::error::Mp4Error;
use crate::fragment::{Fragment, Sample, validate};
use crate::init::{InitSegment, init_segment};
use crate::params::H264Params;

/// Duration given to the first keyframes-mode sample, before an interval is known (2 s).
const KEY_DEFAULT_TICKS: u64 = 180_000;
/// Shortest keyframes-mode sample duration (0.5 s).
const KEY_MIN_TICKS: u64 = 45_000;
/// Longest keyframes-mode sample duration (5 s).
const KEY_MAX_TICKS: u64 = 450_000;
/// Duration repeated when an epoch ends having seen a single frame (25 fps).
const FALLBACK_TICKS: u32 = 3_600;

/// Which frames a [`LiveWriter`] emits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveMode {
    /// Every access unit, one fragment each, held back by one frame to learn its duration.
    All,
    /// Only keyframes, emitted when they arrive, with the clamped interval to the previous one.
    Keyframes,
}

/// One access unit offered to a [`LiveWriter`].
#[derive(Debug, Clone, Copy)]
pub struct LiveFrame<'a> {
    /// AVCC data, no SPS/PPS.
    pub data: &'a [u8],
    /// True for an IDR frame.
    pub is_sync: bool,
    /// Decode time in 90 kHz ticks; must increase from frame to frame within an epoch.
    pub dts: u64,
    /// Parameter sets, when the source (re)sent them.
    pub params: Option<&'a H264Params>,
}

/// One finished live fragment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveFragment {
    /// `mfhd` sequence number, 1, 2, ... per epoch (own space per writer).
    pub sequence: u32,
    /// `tfdt`: media time within the epoch, first keyframe = 0.
    pub tfdt: u64,
    /// Sample duration in 90 kHz ticks.
    pub duration: u32,
    /// Whether the sample is a keyframe.
    pub is_sync: bool,
    /// The complete `moof` + `mdat`.
    pub bytes: Vec<u8>,
    /// Offset in `bytes` of the bare AVCC access unit.
    pub au_offset: usize,
}

/// What [`LiveWriter::push`] produced, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveOutput {
    /// A new epoch with changed parameters began: this is its init segment. Fragments after it
    /// belong to the new epoch; those before it to the old one.
    Init(InitSegment),
    /// A finished fragment.
    Fragment(LiveFragment),
}

#[derive(Debug)]
struct Held {
    data: Vec<u8>,
    dts: u64,
    is_sync: bool,
}

/// Stateful live fragmenter for one stream. Never reset within an epoch.
///
/// An epoch starts at a keyframe (earlier frames are dropped), with `tfdt` 0 and sequence 1. A
/// parameter change ends the epoch: the held frame is flushed with the last duration, frames are
/// dropped until the next keyframe, and that keyframe starts the next epoch with a new init segment.
#[derive(Debug)]
pub struct LiveWriter {
    mode: LiveMode,
    params: H264Params,
    init: InitSegment,
    pending: Option<H264Params>,
    started: bool,
    epoch_base: u64,
    sequence: u32,
    held: Option<Held>,
    last_duration: Option<u32>,
    last_dts: Option<u64>,
    last_key_dts: Option<u64>,
}

impl LiveWriter {
    /// A writer whose first epoch uses `params`.
    ///
    /// # Errors
    /// [`Mp4Error::BoxTooLarge`] from the init segment (unreachable with bounded parameters).
    pub fn new(params: &H264Params, mode: LiveMode) -> Result<Self, Mp4Error> {
        Ok(Self {
            mode,
            init: init_segment(params)?,
            params: params.clone(),
            pending: None,
            started: false,
            epoch_base: 0,
            sequence: 0,
            held: None,
            last_duration: None,
            last_dts: None,
            last_key_dts: None,
        })
    }

    /// The init segment of the current (or next, if none is running) epoch.
    #[must_use]
    pub fn init(&self) -> &InitSegment {
        &self.init
    }

    /// The mode this writer was built with.
    #[must_use]
    pub fn mode(&self) -> LiveMode {
        self.mode
    }

    /// Offer one frame. On error nothing has changed and the frame is not consumed.
    ///
    /// # Errors
    /// [`Mp4Error::EmptySample`], [`Mp4Error::SampleTooLarge`], [`Mp4Error::InvalidAvcc`] for a
    /// bad frame; [`Mp4Error::TimeNotIncreasing`], [`Mp4Error::IntervalTooLarge`],
    /// [`Mp4Error::SequenceExhausted`] or [`Mp4Error::BoxTooLarge`] otherwise.
    pub fn push(&mut self, frame: &LiveFrame<'_>) -> Result<Vec<LiveOutput>, Mp4Error> {
        validate(&[Sample {
            data: frame.data,
            duration: 0,
            is_sync: frame.is_sync,
        }])?;
        let effective = self.pending.as_ref().unwrap_or(&self.params);
        let changed = frame.params.filter(|p| *p != effective);
        let mut out = Vec::new();
        if self.started && changed.is_none() {
            if let Some(prev) = self.last_dts
                && frame.dts <= prev
            {
                return Err(Mp4Error::TimeNotIncreasing {
                    previous: prev,
                    dts: frame.dts,
                });
            }
            let emit = self.continue_fragment(frame)?;
            self.commit(frame, emit, &mut out);
            return Ok(out);
        }
        // The epoch ends (parameter change) or has not started. Everything fallible comes first.
        let flush = if self.started {
            self.flush_fragment()?
        } else {
            None
        };
        if !frame.is_sync {
            // Dropped until a keyframe; a change is remembered for that keyframe.
            let pending = changed.cloned();
            if self.started {
                self.reset_epoch();
            }
            if pending.is_some() {
                self.pending = pending;
            }
            out.extend(flush.map(LiveOutput::Fragment));
            return Ok(out);
        }
        let next = changed
            .or(self.pending.as_ref())
            .filter(|p| **p != self.params);
        let new_init = match next {
            Some(p) => Some((p.clone(), init_segment(p)?)),
            None => None,
        };
        let emit = self.begin_fragment(frame)?;
        if self.started {
            self.reset_epoch();
        }
        out.extend(flush.map(LiveOutput::Fragment));
        if let Some((p, init)) = new_init {
            self.params = p;
            self.init = init.clone();
            out.push(LiveOutput::Init(init));
        }
        self.pending = None;
        self.started = true;
        self.epoch_base = frame.dts;
        self.commit(frame, emit, &mut out);
        Ok(out)
    }

    /// End the running epoch (source stall, shutdown): flush the held frame with the last
    /// duration. The next frame must be a keyframe to start a new epoch.
    ///
    /// # Errors
    /// [`Mp4Error::SequenceExhausted`] or [`Mp4Error::BoxTooLarge`].
    pub fn end_epoch(&mut self) -> Result<Option<LiveFragment>, Mp4Error> {
        let f = self.flush_fragment()?;
        if self.started {
            self.reset_epoch();
        }
        Ok(f)
    }

    fn reset_epoch(&mut self) {
        self.started = false;
        self.sequence = 0;
        self.held = None;
        self.last_duration = None;
        self.last_dts = None;
        self.last_key_dts = None;
    }

    fn next_sequence(&self) -> Result<u32, Mp4Error> {
        self.sequence
            .checked_add(1)
            .ok_or(Mp4Error::SequenceExhausted)
    }

    fn flush_fragment(&self) -> Result<Option<LiveFragment>, Mp4Error> {
        match &self.held {
            Some(h) if self.started => Ok(Some(Self::build(
                self.next_sequence()?,
                h.dts.saturating_sub(self.epoch_base),
                self.last_duration.unwrap_or(FALLBACK_TICKS),
                &h.data,
                h.is_sync,
            )?)),
            _ => Ok(None),
        }
    }

    /// First frame of an epoch: nothing to emit in `All` mode (it is held), a keyframe view in
    /// `Keyframes` mode.
    fn begin_fragment(&self, frame: &LiveFrame<'_>) -> Result<Option<LiveFragment>, Mp4Error> {
        match self.mode {
            LiveMode::All => Ok(None),
            LiveMode::Keyframes => Ok(Some(Self::build(
                1,
                0,
                clamp_key(KEY_DEFAULT_TICKS)?,
                frame.data,
                true,
            )?)),
        }
    }

    fn continue_fragment(&self, frame: &LiveFrame<'_>) -> Result<Option<LiveFragment>, Mp4Error> {
        match self.mode {
            LiveMode::All => match &self.held {
                Some(h) => {
                    let ticks = frame.dts.saturating_sub(h.dts);
                    let dur =
                        u32::try_from(ticks).map_err(|_| Mp4Error::IntervalTooLarge { ticks })?;
                    Ok(Some(Self::build(
                        self.next_sequence()?,
                        h.dts.saturating_sub(self.epoch_base),
                        dur,
                        &h.data,
                        h.is_sync,
                    )?))
                }
                None => Ok(None),
            },
            LiveMode::Keyframes => {
                if !frame.is_sync {
                    return Ok(None);
                }
                let ticks = self
                    .last_key_dts
                    .map_or(KEY_DEFAULT_TICKS, |k| frame.dts.saturating_sub(k));
                Ok(Some(Self::build(
                    self.next_sequence()?,
                    frame.dts.saturating_sub(self.epoch_base),
                    clamp_key(ticks)?,
                    frame.data,
                    true,
                )?))
            }
        }
    }

    /// Apply the effects of an accepted frame (infallible).
    fn commit(
        &mut self,
        frame: &LiveFrame<'_>,
        emit: Option<LiveFragment>,
        out: &mut Vec<LiveOutput>,
    ) {
        if let Some(f) = emit {
            self.sequence = f.sequence;
            self.last_duration = Some(f.duration);
            out.push(LiveOutput::Fragment(f));
        }
        self.last_dts = Some(frame.dts);
        match self.mode {
            LiveMode::All => {
                self.held = Some(Held {
                    data: frame.data.to_vec(),
                    dts: frame.dts,
                    is_sync: frame.is_sync,
                });
            }
            LiveMode::Keyframes => {
                if frame.is_sync {
                    self.last_key_dts = Some(frame.dts);
                }
            }
        }
    }

    fn build(
        sequence: u32,
        tfdt: u64,
        duration: u32,
        data: &[u8],
        is_sync: bool,
    ) -> Result<LiveFragment, Mp4Error> {
        let mut bytes = Vec::with_capacity(data.len().saturating_add(128));
        Fragment::write(
            sequence,
            tfdt,
            &[Sample {
                data,
                duration,
                is_sync,
            }],
            &mut bytes,
        )?;
        Ok(LiveFragment {
            sequence,
            tfdt,
            duration,
            is_sync,
            au_offset: bytes.len().saturating_sub(data.len()),
            bytes,
        })
    }
}

fn clamp_key(ticks: u64) -> Result<u32, Mp4Error> {
    u32::try_from(ticks.clamp(KEY_MIN_TICKS, KEY_MAX_TICKS)).map_err(|_| Mp4Error::BoxTooLarge)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequence_exhaustion_is_an_error_not_a_wrap() {
        let sps = [0x67, 0x42, 0xc0, 0x0a, 0xf8, 0x41, 0xa2];
        let pps = [0x68, 0xce, 0x38, 0x80];
        let params = H264Params::new(&sps, &pps).unwrap();
        let mut w = LiveWriter::new(&params, LiveMode::Keyframes).unwrap();
        let k = [0, 0, 0, 2, 0x65, 0x88];
        let frame = |dts| LiveFrame {
            data: &k,
            is_sync: true,
            dts,
            params: None,
        };
        w.push(&frame(0)).unwrap();
        w.sequence = u32::MAX;
        assert!(matches!(
            w.push(&frame(10)),
            Err(Mp4Error::SequenceExhausted)
        ));
        assert_eq!(w.sequence, u32::MAX);
        let mut w = LiveWriter::new(&params, LiveMode::All).unwrap();
        w.push(&LiveFrame { dts: 0, ..frame(0) }).unwrap();
        w.sequence = u32::MAX;
        assert!(matches!(
            w.push(&frame(10)),
            Err(Mp4Error::SequenceExhausted)
        ));
        assert!(matches!(w.end_epoch(), Err(Mp4Error::SequenceExhausted)));
    }
}
