//! Live fragment writer (ADR 0008 sections 2 and 3): one `moof` + `mdat` per access unit, or
//! keyframes only for idle tiles. Pure bytes in, bytes out; built on [`Fragment`], no new box code.

use crate::error::Mp4Error;
use crate::fragment::{Fragment, Sample, validate};
use crate::init::{InitSegment, init_segment};
use crate::params::H264Params;

/// Largest gap, in 90 kHz ticks, between two accepted frames that keeps an epoch: 120 s, the upper
/// bound of `live.window_max_age_secs` in ADR 0008 section 1. After a loss the next keyframe may
/// arrive up to one GOP later and the held frame spans the gap; a GOP older than the window age is
/// an overrun anyway.
pub const MAX_GAP_TICKS: u64 = 120 * 90_000;

/// Duration given to the first keyframes-mode sample, before an interval is known (2 s).
const KEY_DEFAULT_TICKS: u32 = 180_000;
/// Shortest keyframes-mode sample duration (0.5 s).
const KEY_MIN_TICKS: u32 = 45_000;
/// Longest keyframes-mode sample duration (5 s).
const KEY_MAX_TICKS: u32 = 450_000;
const _: () = assert!(KEY_MIN_TICKS <= KEY_DEFAULT_TICKS && KEY_DEFAULT_TICKS <= KEY_MAX_TICKS);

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
    /// A new epoch began (every epoch, including the first): its init segment. Fragments after
    /// it belong to the new epoch; those before it to the old one.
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
            started: false,
            epoch_base: 0,
            sequence: 0,
            held: None,
            last_duration: None,
            last_dts: None,
            last_key_dts: None,
        })
    }

    /// A convenience accessor: the init segment of the current epoch, or of the next one when
    /// none is running or a parameter change is pending (a change seen but not yet at a
    /// keyframe). Consumers follow the stream by [`LiveOutput::Init`], never by this.
    #[must_use]
    pub fn init(&self) -> &InitSegment {
        &self.init
    }

    /// The mode this writer was built with.
    #[must_use]
    pub fn mode(&self) -> LiveMode {
        self.mode
    }

    /// Takes back the sequence number of the fragment the last [`LiveWriter::push`] emitted, for a caller that
    /// discarded it (a `Keyframes` writer whose view was not built), so the numbers its consumers see stay
    /// 1, 2, 3 without a hole. Valid only right after a push that emitted a fragment; it never goes below 0.
    pub fn release_last_sequence(&mut self) {
        self.sequence = self.sequence.saturating_sub(1);
    }

    /// The buffer capacity of the frame held back (All mode), 0 when none is held: what a caller that
    /// charges memory must count for the writer's copy of the frame (at most `MAX_SAMPLE_LEN` of data).
    #[must_use]
    pub fn held_capacity(&self) -> usize {
        self.held.as_ref().map_or(0, |h| h.data.capacity())
    }

    /// Offer one frame. On error nothing has changed and the frame is not consumed.
    ///
    /// `frame.dts` must come from the core `MediaClock` (strictly increasing), and must be
    /// strictly increasing from the last accepted frame inside a running epoch
    /// ([`Mp4Error::TimeNotIncreasing`]). Frames the caller drops after a loss leave a gap: a gap
    /// of at most [`MAX_GAP_TICKS`] keeps the epoch (ADR 0008 section 1, *Loss*) and the held
    /// frame spans it. A **keyframe** beyond that gap ends the epoch (the held frame is flushed)
    /// and starts a new one with an [`LiveOutput::Init`], with no error. A **non-key** frame
    /// beyond it is refused with [`Mp4Error::StepTooLarge`] and nothing changes: treat it as a
    /// loss. Recovery after a sequence error is [`LiveWriter::end_epoch`].
    ///
    /// Every epoch, the first included (also one that restarts with unchanged parameters, or
    /// after a flap back to the old ones), is announced by [`LiveOutput::Init`] before its first
    /// fragment, so a consumer never sees `tfdt` or `sequence` go backwards within one init.
    ///
    /// A rejected frame does not consume its `params`: the caller carries them forward on a
    /// later frame (after `end_epoch` where the error calls for it).
    ///
    /// # Errors
    /// [`Mp4Error::EmptySample`], [`Mp4Error::SampleTooLarge`], [`Mp4Error::InvalidAvcc`] for a
    /// bad frame; [`Mp4Error::TimeNotIncreasing`], [`Mp4Error::StepTooLarge`],
    /// [`Mp4Error::SequenceExhausted`] or [`Mp4Error::BoxTooLarge`] otherwise.
    ///
    /// The frame data is copied when it is held (All mode); the caller's charged buffer is not
    /// consumed, so a caller that charges memory must count that copy (at most `MAX_SAMPLE_LEN`),
    /// or use [`LiveWriter::push_owned`], which takes the buffer instead.
    pub fn push(&mut self, frame: &LiveFrame<'_>) -> Result<Vec<LiveOutput>, Mp4Error> {
        let out = self.push_inner(frame)?;
        if let Some(h) = self.held.as_mut().filter(|h| h.data.is_empty()) {
            h.data = frame.data.to_vec();
        }
        Ok(out)
    }

    /// [`LiveWriter::push`] for a caller that hands over its buffer: the held frame (All mode) **is** that
    /// buffer, so a caller that charges memory counts it once. The same contract otherwise; on an error the
    /// buffer is dropped (the frame is not held), and the caller's parameter sets are not consumed.
    ///
    /// # Errors
    /// As [`LiveWriter::push`].
    pub fn push_owned(
        &mut self,
        data: Vec<u8>,
        is_sync: bool,
        dts: u64,
        params: Option<&H264Params>,
    ) -> Result<Vec<LiveOutput>, Mp4Error> {
        let frame = LiveFrame {
            data: &data,
            is_sync,
            dts,
            params,
        };
        let out = self.push_inner(&frame)?;
        if let Some(h) = self.held.as_mut().filter(|h| h.data.is_empty()) {
            h.data = data;
        }
        Ok(out)
    }

    /// The shared body. In `All` mode the accepted frame is recorded as held with an **empty** buffer
    /// that the caller fills right after (it chooses between copying and taking the buffer); `validate`
    /// has refused an empty frame, so an empty held buffer always means "to be filled".
    fn push_inner(&mut self, frame: &LiveFrame<'_>) -> Result<Vec<LiveOutput>, Mp4Error> {
        validate(&[Sample {
            data: frame.data,
            duration: 0,
            is_sync: frame.is_sync,
        }])?;
        let changed = frame.params.filter(|p| **p != self.params);
        let mut out = Vec::new();
        let mut gap_restart = false;
        if self.started && changed.is_none() {
            if let Some(prev) = self.last_dts {
                if frame.dts <= prev {
                    return Err(Mp4Error::TimeNotIncreasing {
                        previous: prev,
                        dts: frame.dts,
                    });
                }
                let ticks = frame.dts.saturating_sub(prev);
                if ticks > MAX_GAP_TICKS {
                    if !frame.is_sync {
                        return Err(Mp4Error::StepTooLarge {
                            ticks,
                            max: MAX_GAP_TICKS,
                        });
                    }
                    gap_restart = true;
                }
            }
            if !gap_restart {
                let emit = self.continue_fragment(frame)?;
                self.commit(frame, emit, &mut out);
                return Ok(out);
            }
        }
        // The epoch ends (parameter change, keyframe beyond the gap) or has not started. Everything fallible comes first.
        let changed_init = match changed {
            Some(p) => Some((p.clone(), init_segment(p)?)),
            None => None,
        };
        let flush = if self.started {
            self.flush_fragment()?
        } else {
            None
        };
        let emit = if frame.is_sync {
            self.begin_fragment(frame)?
        } else {
            None
        };
        if self.started {
            self.reset_epoch();
        }
        out.extend(flush.map(LiveOutput::Fragment));
        if let Some((p, init)) = changed_init {
            // Taken now, also for a non-keyframe, so that `init()` is the next epoch's segment.
            self.params = p;
            self.init = init;
        }
        if !frame.is_sync {
            // Dropped until a keyframe.
            return Ok(out);
        }
        out.push(LiveOutput::Init(self.init.clone()));
        self.started = true;
        self.epoch_base = frame.dts;
        self.commit(frame, emit, &mut out);
        Ok(out)
    }

    /// End the running epoch (source stall, shutdown, or recovery after a time or sequence
    /// error): flush the held frame with the last duration. The next frame must be a keyframe
    /// to start a new epoch. The epoch is reset even when the flush fails.
    ///
    /// # Errors
    /// [`Mp4Error::SequenceExhausted`] or [`Mp4Error::BoxTooLarge`] from the flushed fragment.
    pub fn end_epoch(&mut self) -> Result<Option<LiveFragment>, Mp4Error> {
        let f = self.flush_fragment();
        if self.started {
            self.reset_epoch();
        }
        f
    }

    fn reset_epoch(&mut self) {
        self.started = false;
        self.sequence = 0;
        self.held = None;
        self.last_duration = None;
        // `last_dts` and `last_key_dts` are overwritten by the first frame of the next epoch.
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
                KEY_DEFAULT_TICKS,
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
                    // `push` has already bounded the gap by `MAX_GAP_TICKS`, far below `u32::MAX`.
                    let dur = u32::try_from(ticks).unwrap_or(u32::MAX);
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
                let ticks = self.last_key_dts.map_or(KEY_DEFAULT_TICKS, |k| {
                    u32::try_from(frame.dts.saturating_sub(k)).unwrap_or(u32::MAX)
                });
                Ok(Some(Self::build(
                    self.next_sequence()?,
                    frame.dts.saturating_sub(self.epoch_base),
                    ticks.clamp(KEY_MIN_TICKS, KEY_MAX_TICKS),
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
                    data: Vec::new(),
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

    #[test]
    fn push_owned_holds_the_callers_buffer_and_matches_push() {
        let sps = [0x67, 0x42, 0xc0, 0x0a, 0xf8, 0x41, 0xa2];
        let pps = [0x68, 0xce, 0x38, 0x80];
        let params = H264Params::new(&sps, &pps).unwrap();
        let k = vec![0, 0, 0, 2, 0x65, 0x88];
        let d = vec![0, 0, 0, 2, 0x41, 0x9a];
        let mut a = LiveWriter::new(&params, LiveMode::All).unwrap();
        let mut b = LiveWriter::new(&params, LiveMode::All).unwrap();
        let mut keep = Vec::new();
        for (i, (data, sync)) in [(k.clone(), true), (d.clone(), false), (d, false)]
            .into_iter()
            .enumerate()
        {
            let dts = u64::try_from(i).unwrap() * 3600;
            let via_ref = a
                .push(&LiveFrame {
                    data: &data,
                    is_sync: sync,
                    dts,
                    params: None,
                })
                .unwrap();
            let ptr = data.as_ptr();
            let via_own = b.push_owned(data, sync, dts, None).unwrap();
            assert_eq!(via_ref, via_own, "frame {i}");
            // The held frame is the very buffer handed over: no second copy.
            assert_eq!(b.held.as_ref().map(|h| h.data.as_ptr()), Some(ptr));
            assert_ne!(a.held.as_ref().map(|h| h.data.as_ptr()), Some(ptr));
            keep.push(via_own);
        }
    }

    #[test]
    fn a_released_sequence_number_is_used_again_without_a_hole() {
        let sps = [0x67, 0x42, 0xc0, 0x0a, 0xf8, 0x41, 0xa2];
        let pps = [0x68, 0xce, 0x38, 0x80];
        let params = H264Params::new(&sps, &pps).unwrap();
        let mut w = LiveWriter::new(&params, LiveMode::Keyframes).unwrap();
        let k = [0, 0, 0, 2, 0x65, 0x88];
        let seq = |w: &mut LiveWriter, dts| {
            let out = w.push_owned(k.to_vec(), true, dts, None).unwrap();
            out.iter().find_map(|o| match o {
                LiveOutput::Fragment(f) => Some(f.sequence),
                LiveOutput::Init(_) => None,
            })
        };
        assert_eq!(seq(&mut w, 0), Some(1));
        w.release_last_sequence(); // the first view was discarded
        assert_eq!(seq(&mut w, 90_000), Some(1));
        assert_eq!(seq(&mut w, 180_000), Some(2));
        let mut fresh = LiveWriter::new(&params, LiveMode::Keyframes).unwrap();
        fresh.release_last_sequence();
        assert_eq!(seq(&mut fresh, 0), Some(1), "never below zero");
    }

    #[test]
    fn held_capacity_is_the_held_buffer_and_zero_when_none_is_held() {
        let sps = [0x67, 0x42, 0xc0, 0x0a, 0xf8, 0x41, 0xa2];
        let pps = [0x68, 0xce, 0x38, 0x80];
        let params = H264Params::new(&sps, &pps).unwrap();
        let make = || {
            let mut data = Vec::with_capacity(500);
            data.extend_from_slice(&[0, 0, 0, 2, 0x65, 0x88]);
            data
        };
        let data = make();
        let cap = data.capacity();
        assert!(cap >= 500);
        let mut all = LiveWriter::new(&params, LiveMode::All).unwrap();
        assert_eq!(all.held_capacity(), 0);
        all.push_owned(data, true, 0, None).unwrap();
        assert_eq!(all.held_capacity(), cap);
        all.end_epoch().unwrap();
        assert_eq!(all.held_capacity(), 0);
        let mut key = LiveWriter::new(&params, LiveMode::Keyframes).unwrap();
        key.push_owned(make(), true, 0, None).unwrap();
        assert_eq!(key.held_capacity(), 0, "keyframes mode holds nothing");
    }

    #[test]
    fn push_owned_drops_the_buffer_and_changes_nothing_on_error() {
        let sps = [0x67, 0x42, 0xc0, 0x0a, 0xf8, 0x41, 0xa2];
        let pps = [0x68, 0xce, 0x38, 0x80];
        let params = H264Params::new(&sps, &pps).unwrap();
        let mut w = LiveWriter::new(&params, LiveMode::All).unwrap();
        let k = vec![0, 0, 0, 2, 0x65, 0x88];
        w.push_owned(k.clone(), true, 100, None).unwrap();
        let held = w.held.as_ref().map(|h| (h.dts, h.data.clone()));
        assert!(matches!(
            w.push_owned(k.clone(), true, 100, None),
            Err(Mp4Error::TimeNotIncreasing { .. })
        ));
        assert!(matches!(
            w.push_owned(Vec::new(), true, 200, None),
            Err(Mp4Error::EmptySample)
        ));
        assert_eq!(w.held.as_ref().map(|h| (h.dts, h.data.clone())), held);
    }

    #[test]
    fn end_epoch_resets_even_when_the_flush_fails() {
        let sps = [0x67, 0x42, 0xc0, 0x0a, 0xf8, 0x41, 0xa2];
        let pps = [0x68, 0xce, 0x38, 0x80];
        let params = H264Params::new(&sps, &pps).unwrap();
        let mut w = LiveWriter::new(&params, LiveMode::All).unwrap();
        let k = [0, 0, 0, 2, 0x65, 0x88];
        w.push(&LiveFrame {
            data: &k,
            is_sync: true,
            dts: 0,
            params: None,
        })
        .unwrap();
        w.sequence = u32::MAX;
        assert!(matches!(w.end_epoch(), Err(Mp4Error::SequenceExhausted)));
        assert!(!w.started);
        let out = w
            .push(&LiveFrame {
                data: &k,
                is_sync: true,
                dts: 5,
                params: None,
            })
            .unwrap();
        assert!(matches!(out[0], LiveOutput::Init(_)));
        assert_eq!(w.sequence, 0);
    }
}
