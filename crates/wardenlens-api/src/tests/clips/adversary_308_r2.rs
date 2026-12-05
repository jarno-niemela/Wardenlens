//! Adversary tests, round 2, for the clip and recap routes (#308). They reuse the fakes and the
//! synthetic fMP4 builders of the parent module. Synthetic data only. Time is the atomic test
//! clock; the tokio clock is paused where a timeout could matter.

use super::*;

/// Segment 0 at `T0`: a sync fragment `[0, 1)` then an early-flushed fragment `[1, 2)` whose first
/// sample is not sync. A range from `T0 + 1.5 s` overlaps segment 0 only in its non-sync fragment,
/// so the clip starts at segment 1 (ADR 0008 section 10: "the start moves forward ... in this or a
/// later segment") and segment 0 contributes nothing.
fn put_mid_gop_head(e: &Env) {
    let head = seg_of(
        AVCC_A,
        &[(0, second(100)), (S, vec![(90_000u32, 100u32, false)])],
    );
    e.put(1, Tier::Hot, T0, head, 2_000);
}

/// `n` one-second sync segments after the head, back to back from `T0 + 2 s`, ids 2.., the last
/// `archive_last` on the archive tier.
fn put_tail(e: &Env, n: u64, archive_last: bool) {
    for i in 0..n {
        let start = T0 + 2_000 + i64::try_from(i).unwrap() * 1_000;
        let tier = if archive_last && i + 1 == n {
            Tier::Archive
        } else {
            Tier::Hot
        };
        e.put(i + 2, tier, start, seg(AVCC_A, 1), 1_000);
    }
}

/// ADR 0008 section 10: "a range with more is truncated at the 32nd segment with
/// `Wardenlens-Clip-Truncated: max_segments` (never an error)". Here the first listed segment
/// contributes nothing (mid-GOP start), so the listing's 33-row cut drops the probe: 33 usable
/// segments follow and the clip must say it stopped at the cap.
#[tokio::test]
async fn a_clip_cut_at_32_segments_after_a_skipped_first_segment_says_max_segments() {
    let e = env();
    put_mid_gop_head(&e);
    put_tail(&e, 34, false);
    // Range [T0 + 1.5 s, T0 + 36 s): segments 1..=34 overlap it, all usable.
    let resp = e.clip(T0 + 1_500, T0 + 36_000).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let h = resp.headers().clone();
    let n = parse(&bytes_of(resp).await).frags.len();
    assert_eq!(n, 32, "the clip holds the 32 segments the cap allows");
    // The clip ends at T0 + 34 s, 2 s short of `to`, which is older than the open-segment bound:
    // only `max_segments` can explain it.
    assert_eq!(
        hdr(&h, "wardenlens-clip-truncated"),
        Some("max_segments"),
        "a clip cut at the segment cap carries no truncation header (end {:?})",
        hdr(&h, "wardenlens-clip-end-ms"),
    );
}

/// Controller ruling (#308 round 2): only the probe segment, opened to learn that there is more,
/// may fail to open silently; any other needed segment that fails fails the request. With a
/// skipped first segment the 33rd listed segment (index 32) is not a probe: it is the 32nd segment
/// of the clip. Its archive being down must not yield a clip of 31 labelled `max_segments`.
#[tokio::test]
async fn an_unavailable_32nd_clip_segment_at_listing_index_32_is_not_passed_off_as_the_probe() {
    let e = env();
    put_mid_gop_head(&e);
    // 32 tail segments: listing indices 1..=32, all needed; the last (index 32) on the archive.
    put_tail(&e, 32, true);
    // With the archive up the clip is all 32 tail segments and is not truncated (the fixture works).
    let resp = e.clip(T0 + 1_500, T0 + 34_000).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(resp.headers().get("wardenlens-clip-truncated").is_none());
    assert_eq!(parse(&bytes_of(resp).await).frags.len(), 32);
    // Archive down: a needed segment cannot be opened.
    e.files.archive_up.store(false, Ordering::SeqCst);
    let resp = e.clip(T0 + 1_500, T0 + 34_000).await;
    let status = resp.status();
    let truncated = hdr(resp.headers(), "wardenlens-clip-truncated").map(str::to_owned);
    let body = bytes_of(resp).await;
    let frags = if status == StatusCode::OK {
        parse(&body).frags.len()
    } else {
        0
    };
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "a needed segment failed silently: {frags} fragments, truncated {truncated:?}"
    );
}

/// The `SegmentLister` contract returns "at most `limit`" rows a page. An index that returns short
/// pages (5 rows) must not make the clip end early without saying so: the route stops after four
/// pages and plans over 20 segments of the 40 the range holds.
#[tokio::test]
async fn short_index_pages_never_cut_a_clip_silently() {
    let e = env();
    for i in 0..40u64 {
        e.put(
            i + 1,
            Tier::Hot,
            T0 + i64::try_from(i).unwrap() * 1_000,
            seg(AVCC_A, 1),
            1_000,
        );
    }
    e.lister.page_cap.store(5, Ordering::SeqCst);
    let resp = e.clip(T0, T0 + 40_000).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let h = resp.headers().clone();
    let n = parse(&bytes_of(resp).await).frags.len();
    // Either all 32 the cap allows (`max_segments`), or a header that says the clip is short.
    assert!(
        n == 32 || hdr(&h, "wardenlens-clip-truncated").is_some(),
        "{n} of 40 segments served, ending at {:?}, with no truncation header",
        hdr(&h, "wardenlens-clip-end-ms"),
    );
}

/// ADR 0008 section 10: the truncation header says why the clip is shorter than asked. A recap
/// whose event ended 5 s ago, with only 12 s of it indexed (the rest is in the open segment), is
/// cut by the open segment long before the 30 s cap: `open_segment`, not `max_secs` (a client
/// that reads `max_secs` believes it holds the full 30 s).
#[tokio::test]
async fn a_recap_cut_by_the_open_segment_before_its_cap_says_open_segment() {
    let e = env();
    // Indexed: [NOW - 62 s, NOW - 50 s), 12 one-second fragments.
    e.put(1, Tier::Hot, NOW - 62_000, seg(AVCC_A, 12), 12_000);
    // Event [NOW - 60 s, NOW - 5 s]: range [NOW - 62 s, NOW - 32 s) after the 30 s cap.
    e.closed(
        1,
        EventKind::Motion,
        NOW - 60_000,
        NOW - 5_000,
        EndReason::Stopped,
    );
    let resp = e.recap().await;
    assert_eq!(resp.status(), StatusCode::OK);
    let h = resp.headers().clone();
    let n = parse(&bytes_of(resp).await).frags.len();
    assert_eq!(n, 12, "all the indexed data");
    assert_eq!(
        hdr(&h, "wardenlens-clip-end-ms"),
        Some(&*(NOW - 50_000).to_string())
    );
    assert_eq!(
        hdr(&h, "wardenlens-clip-truncated"),
        Some("open_segment"),
        "a 12 s recap ending 18 s before its 30 s cap"
    );
}

// ---- coverage: multi-tick recap, slots after a mid-stream abort, codec change validity --------

/// Over time: a just-closed event is `425` while its segment is open, `200` once the segment is
/// indexed, and `404 no_qualifying_event` once it ended longer ago than the window.
#[tokio::test]
async fn a_recap_moves_from_425_to_200_to_404_as_its_segment_is_indexed_and_ages() {
    let e = env();
    e.put(1, Tier::Hot, NOW - 30_000, seg(AVCC_A, 10), 10_000);
    e.closed(
        1,
        EventKind::Motion,
        NOW - 15_000,
        NOW - 12_000,
        EndReason::Stopped,
    );
    for tick in 0..5i64 {
        e.now.store(NOW + tick * 1_000, Ordering::SeqCst);
        let resp = e.recap().await;
        assert_eq!(resp.status(), StatusCode::TOO_EARLY, "tick {tick}");
        assert_eq!(hdr(resp.headers(), "retry-after"), Some("5"));
    }
    // The segment holding the event closes and is indexed: [NOW - 20 s, NOW - 8 s).
    e.put(2, Tier::Hot, NOW - 20_000, seg(AVCC_A, 12), 12_000);
    e.now.store(NOW + 5_000, Ordering::SeqCst);
    let resp = e.recap().await;
    assert_eq!(resp.status(), StatusCode::OK);
    let h = resp.headers().clone();
    // Range [NOW - 17 s, NOW - 12 s): fragments 4..=8 of segment 2.
    assert_eq!(
        hdr(&h, "wardenlens-clip-start-ms"),
        Some(&*(NOW - 17_000).to_string())
    );
    assert!(h.get("wardenlens-clip-truncated").is_none());
    let p = parse(&bytes_of(resp).await);
    assert_eq!(
        p.frags.iter().map(|f| f.3).collect::<Vec<_>>(),
        [4, 5, 6, 7, 8]
    );
    assert_eq!(u64::from(p.mvhd_ticks), 5 * S);
    // Window edge: ended exactly 600 s ago is in, one millisecond more is out.
    e.now.store(NOW - 12_000 + 600_000, Ordering::SeqCst);
    let resp = e.recap().await;
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = bytes_of(resp).await;
    e.now.store(NOW - 12_000 + 600_001, Ordering::SeqCst);
    let (status, code) = error_code(e.recap().await).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::NOT_FOUND, "no_qualifying_event")
    );
    assert_eq!(e.files.open_handles(), 0);
}

/// A body aborted mid-stream by a changed fragment gives back its slot and its handles: with a
/// cap of one, the next clip is served.
#[tokio::test(start_paused = true)]
async fn a_body_aborted_by_a_changed_fragment_frees_its_slot() {
    let e = env_with(
        Limits {
            download_idle: IDLE,
            clip_max_concurrent: 1,
            clip_max_concurrent_per_principal: 2,
            ..LIMITS
        },
        ClipLimits::default(),
        true,
    );
    let bytes = fat(3, 1_000);
    let second_at = fragment_table(&mut SliceSource(&bytes), None)
        .unwrap()
        .fragments[1]
        .offset;
    e.put(1, Tier::Hot, T0, bytes, 3_000);
    let resp = e.clip(T0, T0 + 3_000).await;
    assert_eq!(resp.status(), StatusCode::OK);
    e.files.sabotage_from.store(second_at, Ordering::SeqCst);
    let mut body = resp.into_body();
    let mut failed = false;
    while let Some(frame) = body.frame().await {
        failed |= frame.is_err();
    }
    assert!(failed);
    drop(body);
    e.files.sabotage_from.store(u64::MAX, Ordering::SeqCst);
    // No idle timer is involved: wait, bounded, for the pump to give its handles back.
    for _ in 0..10_000 {
        if e.files.open_handles() == 0 {
            break;
        }
        settle().await;
    }
    assert_eq!(e.files.open_handles(), 0);
    // The slot goes when the pump has seen the body dropped (#395): a few turns after the handles.
    let mut resp = e.clip(T0, T0 + 3_000).await;
    for _ in 0..100 {
        if resp.status() == StatusCode::OK {
            break;
        }
        settle().await;
        resp = e.clip(T0, T0 + 3_000).await;
    }
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "the aborted clip kept its slot"
    );
    let _ = bytes_of(resp).await;
}

/// A clip that ends at a codec change is a valid fMP4 of the first codec only: the init is A's
/// (its `avcC`), every fragment is from A, the `tfdt`s are contiguous from 0 and the durations in
/// the init equal their sum.
#[tokio::test]
async fn a_codec_change_clip_is_one_valid_fmp4_of_the_first_codec() {
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 3), 3_000);
    e.put(2, Tier::Hot, T0 + 3_000, seg(AVCC_B, 3), 3_000);
    e.put(3, Tier::Hot, T0 + 6_000, seg(AVCC_A, 3), 3_000);
    let resp = e.clip(T0 + 1_000, T0 + 9_000).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let h = resp.headers().clone();
    assert_eq!(hdr(&h, "wardenlens-clip-truncated"), Some("codec_change"));
    let body = bytes_of(resp).await;
    assert_eq!(hdr(&h, "content-length"), Some(&*body.len().to_string()));
    let t = fragment_table(&mut SliceSource(&body), None).unwrap();
    assert_eq!(t.avcc, AVCC_A);
    let p = parse(&body);
    assert_eq!(p.frags, vec![(0, true, 1, 2), (S, true, 2, 3)]);
    assert_eq!(u64::from(p.mvhd_ticks), 2 * S);
    assert_eq!(
        hdr(&h, "wardenlens-clip-end-ms"),
        Some(&*(T0 + 3_000).to_string())
    );
}
