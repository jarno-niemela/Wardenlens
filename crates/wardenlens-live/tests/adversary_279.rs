//! Adversary tests for PR #538 (ticket #279, ADR 0013 section 3.5): the staging restream reader assumes that
//! what one all-frames subscriber of a production hub receives is a strict chain: `mfhd` rises by exactly one,
//! each `tfdt` equals the previous `tfdt` plus the previous duration (a loss is spanned by the fragment before
//! it, never a hole), one sample per fragment, and an `mdat` payload that is a whole AVCC access unit. These
//! tests pin those producer-side facts through the public API, so a hub change that breaks the reader's
//! assumptions fails here. Injected constant clock (TEST-5); synthetic frames only.

#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::indexing_slicing,
    reason = "an integration test: unwrap and plain arithmetic are the assertions"
)]

use std::sync::Arc;

use wardenlens_core::camera::CameraId;
use wardenlens_core::catalogue::StreamRole;
use wardenlens_core::mp4box::{SliceSource, fragment_table};
use wardenlens_core::time::{MonoMs, MonotonicClock, Timestamp};
use wardenlens_core::video::{Frame, H264Params};
use wardenlens_live::{HubFragment, HubItem, LiveHub, LiveLimits, LiveLimitsInput, Subscription};

struct Still;
impl MonotonicClock for Still {
    fn now(&self) -> MonoMs {
        MonoMs::from_millis(0)
    }
}

fn hub() -> LiveHub<Still> {
    LiveHub::new(
        CameraId::new("cam-adv279").unwrap(),
        StreamRole::Main,
        LiveLimits::new(LiveLimitsInput::default()).unwrap(),
        Still,
    )
}

fn params() -> H264Params {
    H264Params::new(
        vec![0x67, 0x42, 0xc0, 0x0a, 0xf8, 0x41, 0xa2],
        vec![0x68, 0xce, 0x38, 0x80],
    )
}

/// An access unit of two NAL units (so the tiling check sees more than one prefix).
fn au(key: bool, len: usize) -> Vec<u8> {
    let first = len / 2;
    let second = len - first;
    let mut d = Vec::with_capacity(len + 8);
    d.extend_from_slice(&u32::try_from(first).unwrap().to_be_bytes());
    d.push(if key { 0x65 } else { 0x41 });
    // first_mb_in_slice 0, slice_type 0 (P) or 2 (I): never a B slice.
    d.push(if key { 0xb8 } else { 0xc0 });
    d.resize(4 + first, 0);
    d.extend_from_slice(&u32::try_from(second).unwrap().to_be_bytes());
    d.push(if key { 0x65 } else { 0x41 });
    d.push(if key { 0xb8 } else { 0xc0 });
    d.resize(8 + first + second, 0);
    d
}

fn frame(key: bool, rtp: u32, discontinuity: bool) -> Frame {
    Frame::new(
        au(key, 200 + (rtp as usize % 97)),
        key,
        rtp,
        Timestamp::from_unix_millis(1_700_000_000_000),
        Some(params()),
        discontinuity,
    )
}

fn drain(s: &mut Subscription) -> (Vec<Arc<HubFragment>>, Option<HubItem>) {
    let mut out = Vec::new();
    while let Some(item) = s.try_next() {
        match item {
            HubItem::Fragment(f) => out.push(f),
            other => return (out, Some(other)),
        }
    }
    (out, None)
}

/// The chain rules of ADR 0013 section 3.5 that the reader enforces or flags.
fn assert_chain(frags: &[Arc<HubFragment>], what: &str) {
    assert!(!frags.is_empty(), "{what}: no fragment delivered");
    for w in frags.windows(2) {
        assert_eq!(w[1].seq(), w[0].seq() + 1, "{what}: mfhd must rise by one");
        assert_eq!(
            w[1].tfdt(),
            w[0].tfdt() + u64::from(w[0].duration()),
            "{what}: tfdt must be the previous tfdt plus the previous duration"
        );
    }
}

/// Each fragment, parsed with the core table walker the restream reader reuses, is one sample whose `mdat`
/// payload is exactly the access unit and is tiled by its 4-byte length prefixes.
fn assert_wire_shape(s: &Subscription, frags: &[Arc<HubFragment>]) {
    let init = s.init().init_segment.clone();
    for f in frags {
        let mut buf = init.to_vec();
        buf.extend_from_slice(f.bytes());
        let table = fragment_table(&mut SliceSource(&buf), None).unwrap();
        assert_eq!(table.fragments.len(), 1);
        let e = table.fragments[0];
        assert_eq!(e.sample_count, 1, "one sample per fragment");
        assert!(e.moof_len <= 4096, "moof at most 4 KiB");
        assert_eq!(e.tfdt, f.tfdt());
        assert_eq!(e.duration_ticks, u64::from(f.duration()));
        assert_eq!(e.first_sample_sync, f.is_sync());
        let start = usize::try_from(e.offset + e.moof_len + 8).unwrap();
        let end = usize::try_from(e.offset + e.moof_len + e.mdat_len).unwrap();
        let payload = &buf[start..end];
        assert_eq!(payload, f.au().as_ref(), "mdat payload is the access unit");
        let mut at = 0usize;
        while at < payload.len() {
            let n = u32::from_be_bytes(payload[at..at + 4].try_into().unwrap()) as usize;
            assert!(n > 0, "zero-length NAL");
            at += 4 + n;
        }
        assert_eq!(
            at,
            payload.len(),
            "length prefixes tile the payload exactly"
        );
    }
}

/// A loss on production (a discontinuity, then deltas dropped until the next keyframe) shows to a subscriber
/// as one long fragment, not as a hole: the reader's "conforming hub never produces either" holds.
#[test]
fn a_loss_is_spanned_without_a_hole_in_mfhd_or_tfdt() {
    let h = hub();
    h.publish(frame(true, 0, false));
    let mut s = h.subscribe().unwrap();
    for i in 1..10u32 {
        h.publish(frame(false, i * 3600, false));
    }
    // Loss: the next delta carries the discontinuity, two more deltas, then a keyframe.
    h.publish(frame(false, 10 * 3600, true));
    h.publish(frame(false, 11 * 3600, false));
    h.publish(frame(false, 12 * 3600, false));
    h.publish(frame(true, 13 * 3600, false));
    for i in 14..20u32 {
        h.publish(frame(false, i * 3600, false));
    }
    let (frags, end) = drain(&mut s);
    assert!(
        end.is_none(),
        "the subscription must survive a loss: {end:?}"
    );
    assert_chain(&frags, "loss");
    // The fragment before the gap spans it: 9 -> 13 is four frame intervals.
    let before = frags.iter().find(|f| f.tfdt() == 9 * 3600).unwrap();
    assert_eq!(before.duration(), 4 * 3600);
    assert_wire_shape(&s, &frags);
}

/// A reader that joins mid-GOP starts at that GOP's keyframe, with whatever `mfhd` it has (not 1), and the
/// chain holds from there; a second GOP follows without a hole.
#[test]
fn a_mid_gop_join_starts_at_the_keyframe_and_the_chain_holds() {
    let h = hub();
    for i in 0..25u32 {
        h.publish(frame(i % 10 == 0, i * 3000, false));
    }
    let mut s = h.subscribe().unwrap();
    for i in 25..45u32 {
        h.publish(frame(i % 10 == 0, i * 3000, false));
    }
    let (frags, end) = drain(&mut s);
    assert!(end.is_none(), "{end:?}");
    assert!(
        frags[0].is_sync(),
        "the first fragment a reader gets is a keyframe"
    );
    assert_eq!(frags[0].tfdt(), 20 * 3000, "the current GOP's keyframe");
    assert!(frags[0].seq() > 1);
    assert_chain(&frags, "mid-GOP join");
    assert_wire_shape(&s, &frags);
}

/// A camera timestamp jump of 200 s at a keyframe (over the muxer's 120 s gap bound) must never hand an
/// existing reader a `tfdt` or `mfhd` that breaks the chain within the same init: either the chain holds (the
/// hub's media clock absorbs the jump) or the reader is ended and reconnects to a new `moov`.
#[test]
fn a_timestamp_jump_at_a_keyframe_never_breaks_the_chain_within_one_init() {
    let h = hub();
    h.publish(frame(true, 0, false));
    let mut s = h.subscribe().unwrap();
    for i in 1..5u32 {
        h.publish(frame(false, i * 3600, false));
    }
    h.publish(frame(true, 4 * 3600 + 200 * 90_000, false));
    for i in 1..5u32 {
        h.publish(frame(false, 4 * 3600 + 200 * 90_000 + i * 3600, false));
    }
    let (frags, end) = drain(&mut s);
    assert_chain(&frags, "timestamp jump");
    let _ = end; // ended or not, the chain above must hold
    assert_wire_shape(&s, &frags);
}
