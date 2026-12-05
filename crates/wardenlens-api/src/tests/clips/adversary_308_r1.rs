//! Adversary tests, round 1, for the clip and recap routes (#308). They reuse the fakes and the
//! synthetic fMP4 builders of the parent module. Synthetic data only. Time is the atomic test
//! clock, and the tokio clock is paused where a timeout matters.

use super::*;

/// Asks for a good clip until it is served. A slot freed a few ticks late is tolerated; a leaked
/// slot is not (100 rounds of the blocking pool).
async fn served_eventually(e: &Env, from: i64, to: i64) {
    for _ in 0..100 {
        settle().await;
        let resp = e.clip(from, to).await;
        if resp.status() == StatusCode::SERVICE_UNAVAILABLE
            && hdr(resp.headers(), "retry-after") == Some("5")
        {
            continue;
        }
        assert_eq!(resp.status(), StatusCode::OK);
        let _ = bytes_of(resp).await;
        // The slot of this probe goes when its body is gone: a few turns later.
        settle().await;
        return;
    }
    panic!("the download slot was never released");
}

fn one_slot() -> Env {
    env_with(
        Limits {
            download_idle: IDLE,
            clip_max_concurrent: 1,
            clip_max_concurrent_per_principal: 2,
            ..LIMITS
        },
        ClipLimits::default(),
        true,
    )
}

// ---- recap window and edges ------------------------------------------------------------------

/// ADR 0008 section 10: "the recap answers `425 Too Early` with `Retry-After: 5` when no indexed
/// data covers the event's start yet". Here only the pre-roll is indexed (the segment closed 0.5 s
/// before the event started); the event itself is still in the open segment.
#[tokio::test]
async fn recap_whose_event_start_is_not_indexed_is_425_even_when_the_pre_roll_is() {
    let e = env();
    // A: [NOW - 12 s, NOW - 10 s), two one-second fragments. The event is [NOW - 9.5 s, NOW - 5 s].
    e.put(1, Tier::Hot, NOW - 12_000, seg(AVCC_A, 2), 2_000);
    e.closed(
        1,
        EventKind::Motion,
        NOW - 9_500,
        NOW - 5_000,
        EndReason::Stopped,
    );
    let resp = e.recap().await;
    let status = resp.status();
    let h = resp.headers().clone();
    let _ = bytes_of(resp).await;
    assert_eq!(
        status,
        StatusCode::TOO_EARLY,
        "a recap of only the pre-roll (start {:?}, end {:?}, truncated {:?}) holds none of the event",
        hdr(&h, "wardenlens-clip-start-ms"),
        hdr(&h, "wardenlens-clip-end-ms"),
        hdr(&h, "wardenlens-clip-truncated"),
    );
}

/// The pre-roll fallback is for a pre-roll in an *earlier* codec configuration (ADR 0008 section
/// 10). An event that starts in codec A and ends in codec B has its pre-roll in its own codec: the
/// recap must keep it and end at the change (`codec_change`), not drop the pre-roll.
#[tokio::test]
async fn recap_of_an_event_that_starts_in_one_codec_and_ends_in_another_keeps_its_pre_roll() {
    let e = env();
    // A (codec A) [T0, T0 + 8 s), B (codec B) [T0 + 8 s, T0 + 12 s).
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 8), 8_000);
    e.put(2, Tier::Hot, T0 + 8_000, seg(AVCC_B, 4), 4_000);
    // Event [5.5 s, 10 s]: pre-roll from 3.5 s, in A, the codec the event starts in.
    e.closed(
        1,
        EventKind::Motion,
        T0 + 5_500,
        T0 + 10_000,
        EndReason::Stopped,
    );
    let resp = e.recap().await;
    assert_eq!(resp.status(), StatusCode::OK);
    let h = resp.headers().clone();
    let tags: Vec<u8> = parse(&bytes_of(resp).await)
        .frags
        .iter()
        .map(|f| f.3)
        .collect();
    assert_eq!(
        hdr(&h, "wardenlens-clip-truncated"),
        Some("codec_change"),
        "the clip ends at the change"
    );
    // A's fragments [3, 4) to [7, 8): tags 4 to 8. Start T0 + 3 s, not the event's own 5 s.
    assert_eq!(
        hdr(&h, "wardenlens-clip-start-ms"),
        Some(&*(T0 + 3_000).to_string()),
        "the pre-roll was dropped although it shares the event's codec (tags {tags:?})"
    );
    assert_eq!(tags, vec![4, 5, 6, 7, 8]);
}

/// An event whose stored times are ahead of the API's clock (a host clock step back, or the
/// event engine on another clock) must not answer a recap, which has no range in its query, with
/// `400 empty_range`: a client error the client cannot have made.
#[tokio::test]
async fn recap_of_an_event_ahead_of_the_clock_is_not_a_client_error() {
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 8), 8_000);
    e.closed(
        1,
        EventKind::Motion,
        NOW + 10_000,
        NOW + 20_000,
        EndReason::Stopped,
    );
    let resp = e.recap().await;
    let status = resp.status();
    let body = body_string(resp).await;
    assert_ne!(
        status,
        StatusCode::BAD_REQUEST,
        "a recap without a range answered {body}"
    );
}

/// An event that started before the window but ended inside it qualifies (the window is on the
/// end), and its 30 s cap cuts the end.
#[tokio::test]
async fn recap_of_an_event_straddling_the_window_start_is_served_and_capped() {
    let e = env();
    // Segment of 40 s from NOW - 705 s. Event [NOW - 700 s, NOW - 500 s]: it started 100 s
    // before the window start (NOW - 600 s) and ended inside it.
    e.put(1, Tier::Hot, NOW - 705_000, seg(AVCC_A, 40), 40_000);
    e.closed(
        1,
        EventKind::Motion,
        NOW - 700_000,
        NOW - 500_000,
        EndReason::MaxDuration,
    );
    let resp = e.recap().await;
    assert_eq!(resp.status(), StatusCode::OK);
    let h = resp.headers().clone();
    // Range [NOW - 702 s, NOW - 672 s): fragments 3 to 32 of the segment (30 of them).
    assert_eq!(
        hdr(&h, "wardenlens-clip-start-ms"),
        Some(&*(NOW - 702_000).to_string())
    );
    assert_eq!(hdr(&h, "wardenlens-clip-truncated"), Some("max_secs"));
    let p = parse(&bytes_of(resp).await);
    assert_eq!(p.frags.len(), 30);
    assert_eq!(u64::from(p.mvhd_ticks), 30 * S);
}

/// An open event is never a recap, even the only one; a closed eligible event one millisecond
/// before the window is not either, and at the window start it is.
#[tokio::test]
async fn recap_window_edges_and_open_events() {
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 20), 20_000);
    e.put_event(9, EventKind::Motion, T0 + 1_000, EventEnd::Open);
    let (status, code) = error_code(e.recap().await).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::NOT_FOUND, "no_qualifying_event")
    );
    // Ended at NOW - 600 s - 1 ms: outside.
    e.closed(
        1,
        EventKind::Motion,
        T0 + 2_000,
        T0 + 3_000,
        EndReason::Stopped,
    );
    e.now.store(T0 + 3_000 + 600_001, Ordering::SeqCst);
    assert_eq!(e.recap().await.status(), StatusCode::NOT_FOUND);
    e.now.store(T0 + 3_000 + 600_000, Ordering::SeqCst);
    let resp = e.recap().await;
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = bytes_of(resp).await;
}

// ---- slots ---------------------------------------------------------------------------------

/// Every refusal after the slot is taken gives it back: with a cap of one, each failing request is
/// followed by a clip that is served.
#[tokio::test]
async fn the_slot_is_released_on_every_refusal_path() {
    let e = one_slot();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 3), 3_000);
    // A non-sync-only segment, an unwalkable one and an archive one, far from the good data.
    let delta = vec![(0, vec![(90_000u32, 100u32, false)])];
    e.put(2, Tier::Hot, T0 + 10_000, seg_of(AVCC_A, &delta), 1_000);
    let mut junk = seg(AVCC_A, 2);
    junk[4] = b'x';
    e.put(3, Tier::Hot, T0 + 20_000, junk, 2_000);
    e.put(4, Tier::Archive, T0 + 30_000, seg(AVCC_A, 2), 2_000);
    served_eventually(&e, T0, T0 + 3_000).await;

    // No sync start (422), unwalkable (422), no data (404).
    for (from, to, status) in [
        (T0 + 10_000, T0 + 11_000, StatusCode::UNPROCESSABLE_ENTITY),
        (T0 + 20_000, T0 + 22_000, StatusCode::UNPROCESSABLE_ENTITY),
        (T0 + 40_000, T0 + 41_000, StatusCode::NOT_FOUND),
    ] {
        assert_eq!(e.clip(from, to).await.status(), status, "{from}..{to}");
        served_eventually(&e, T0, T0 + 3_000).await;
    }
    // Archive down (503 without Retry-After), then the index unavailable, then the open failing.
    e.files.archive_up.store(false, Ordering::SeqCst);
    let resp = e.clip(T0 + 30_000, T0 + 32_000).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(resp.headers().get(header::RETRY_AFTER).is_none());
    served_eventually(&e, T0, T0 + 3_000).await;
    *e.lister.fail.lock().unwrap() = Some(SegmentListError::Unavailable);
    assert_eq!(
        e.clip(T0, T0 + 3_000).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    *e.lister.fail.lock().unwrap() = None;
    served_eventually(&e, T0, T0 + 3_000).await;
    e.files.fail.lock().unwrap().insert(
        1,
        SegmentOpenError::Io {
            kind: io::ErrorKind::Other,
        },
    );
    assert_eq!(
        e.clip(T0, T0 + 3_000).await.status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );
    e.files.fail.lock().unwrap().clear();
    served_eventually(&e, T0, T0 + 3_000).await;
    // A recap whose event has no data (425 and 404) takes and gives back the slot too.
    e.closed(
        1,
        EventKind::Motion,
        NOW - 40_000,
        NOW - 30_000,
        EndReason::Stopped,
    );
    assert_eq!(e.recap().await.status(), StatusCode::TOO_EARLY);
    served_eventually(&e, T0, T0 + 3_000).await;
    assert_eq!(e.files.open_handles(), 0);
}

/// A client that goes away (before reading, or after one chunk) frees the slot and the handles
/// without any idle timeout running: the tokio clock is paused and never advanced.
#[tokio::test(start_paused = true)]
async fn a_dropped_response_frees_its_slot_without_waiting_for_the_idle_timeout() {
    let e = one_slot();
    e.put(1, Tier::Hot, T0, fat(3, 300_000), 3_000);
    let resp = e.clip(T0, T0 + 3_000).await;
    assert_eq!(resp.status(), StatusCode::OK);
    drop(resp);
    served_eventually(&e, T0, T0 + 1_000).await;
    let mut resp = e.clip(T0, T0 + 3_000).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = resp.body_mut().frame().await.unwrap().unwrap();
    drop(resp);
    served_eventually(&e, T0, T0 + 1_000).await;
    // No idle timer is involved: wait, bounded, for the pump to give its handles back.
    for _ in 0..10_000 {
        if e.files.open_handles() == 0 {
            break;
        }
        settle().await;
    }
    assert_eq!(e.files.open_handles(), 0);
}

// ---- range edges ---------------------------------------------------------------------------

#[tokio::test]
async fn range_edges_table() {
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 4), 4_000);
    // (from, to, status, start header, fragment count)
    let rows: Vec<(i64, i64, StatusCode, Option<i64>, usize)> = vec![
        // from == to
        (T0 + 1_000, T0 + 1_000, StatusCode::BAD_REQUEST, None, 0),
        // a single millisecond inside one fragment
        (T0 + 1_500, T0 + 1_501, StatusCode::OK, Some(T0 + 1_000), 1),
        // exactly on boundaries: [1 s, 2 s) is one fragment, never the next
        (T0 + 1_000, T0 + 2_000, StatusCode::OK, Some(T0 + 1_000), 1),
        // to one millisecond past the boundary takes the next one
        (T0 + 1_000, T0 + 2_001, StatusCode::OK, Some(T0 + 1_000), 2),
        // from one millisecond before the boundary takes the earlier one
        (T0 + 999, T0 + 2_000, StatusCode::OK, Some(T0), 2),
        // to in the future is clamped to now; from in the future is empty
        (
            T0 + 3_000,
            NOW + 1_000_000_000,
            StatusCode::OK,
            Some(T0 + 3_000),
            1,
        ),
        (NOW + 1, NOW + 2, StatusCode::BAD_REQUEST, None, 0),
        // a span over the cap after clamping, and exactly the cap after clamping
        (
            NOW - 300_001,
            NOW + 50_000,
            StatusCode::BAD_REQUEST,
            None,
            0,
        ),
        // the range ends exactly where the data starts: nothing
        (T0 - 5_000, T0, StatusCode::NOT_FOUND, None, 0),
        // the range starts exactly where the data ends: nothing
        (T0 + 4_000, T0 + 5_000, StatusCode::NOT_FOUND, None, 0),
    ];
    for (from, to, status, start, n) in rows {
        let resp = e.clip(from, to).await;
        assert_eq!(resp.status(), status, "{from}..{to}");
        if status == StatusCode::OK {
            assert_eq!(
                hdr(resp.headers(), "wardenlens-clip-start-ms"),
                start.map(|s| s.to_string()).as_deref(),
                "{from}..{to}"
            );
            let p = parse(&bytes_of(resp).await);
            assert_eq!(p.frags.len(), n, "{from}..{to}");
            assert_eq!(p.frags[0].0, 0);
        }
    }
    // The exact cap after clamping is accepted: NOW - 300 s is T0, where the data starts.
    let resp = e.clip(NOW - 300_000, NOW + 50_000).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        hdr(resp.headers(), "wardenlens-clip-start-ms"),
        Some(&*T0.to_string())
    );
    let _ = bytes_of(resp).await;
}

#[tokio::test]
async fn time_spellings_are_equivalent_and_a_leap_second_is_refused() {
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 4), 4_000);
    // T0 is 2023-11-14T22:13:20Z.
    let base = "/api/v1/cameras/cam-1/clip";
    let mut seen = Vec::new();
    for (from, to) in [
        ("2023-11-14T22:13:21Z", "2023-11-14T22:13:23Z"),
        ("2023-11-14t22:13:21z", "2023-11-14t22:13:23.000z"),
        ("2023-11-15T00:13:21%2B02:00", "2023-11-14T20:13:23-02:00"),
        (
            "2023-11-14T22:13:21.000999999Z",
            "2023-11-14T22:13:23.0009Z",
        ),
    ] {
        let resp = e.get(&format!("{base}?from={from}&to={to}")).await;
        assert_eq!(resp.status(), StatusCode::OK, "{from} {to}");
        seen.push((
            hdr(resp.headers(), "wardenlens-clip-start-ms").map(str::to_owned),
            hdr(resp.headers(), "content-length").map(str::to_owned),
        ));
        let _ = bytes_of(resp).await;
    }
    assert!(seen.windows(2).all(|w| w[0] == w[1]), "{seen:?}");
    for bad in [
        "2023-11-14T23:59:60Z",
        "2023-11-14T22:13:21+02:00", // a raw '+' decodes to a space
        "2023-11-14%2022:13:21Z",
        "2023-11-14T22:13:21",
        "2023-02-29T00:00:00Z",
    ] {
        let resp = e
            .get(&format!("{base}?from={bad}&to=2023-11-14T22:13:23Z"))
            .await;
        let (status, code) = error_code(resp).await;
        assert_eq!(
            (status, code.as_str()),
            (StatusCode::BAD_REQUEST, "invalid_time"),
            "{bad}"
        );
    }
}

// ---- keyframes and continuity ----------------------------------------------------------------

#[tokio::test]
async fn a_range_starting_mid_gop_starts_at_the_next_sync_fragment() {
    let e = env();
    let delta = |base: u64| (base, vec![(90_000u32, 100u32, false)]);
    // [0, 1) sync, [1, 2) and [2, 3) early-flushed (non-sync first sample), [3, 4) sync.
    let bytes = seg_of(
        AVCC_A,
        &[
            (0, second(100)),
            delta(S),
            delta(2 * S),
            (3 * S, second(100)),
        ],
    );
    e.put(1, Tier::Hot, T0, bytes, 4_000);
    let resp = e.clip(T0 + 1_500, T0 + 4_000).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        hdr(resp.headers(), "wardenlens-clip-start-ms"),
        Some(&*(T0 + 3_000).to_string())
    );
    let p = parse(&bytes_of(resp).await);
    assert_eq!(p.frags, vec![(0, true, 1, 4)]);
    // A range entirely inside the non-sync run: 422.
    let (status, code) = error_code(e.clip(T0 + 1_000, T0 + 3_000).await).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, "no_sync_start")
    );
}

/// Two segments with a wall-clock gap and unrelated, large source `tfdt`s (64-bit): the output is
/// contiguous from 0, the `mvhd` and `mehd` durations equal the sum, every `mdat` is the source's,
/// and the segment map carries the gap.
#[tokio::test]
async fn multi_segment_output_is_contiguous_and_valid_whatever_the_source_tfdt() {
    let env = env();
    let a_base = 1u64 << 40;
    let b_base = 7u64 << 36;
    let src_a: Vec<(u64, Vec<Sample>)> = (0..3).map(|n| (a_base + n * S, second(200))).collect();
    let src_b: Vec<(u64, Vec<Sample>)> = (0..3).map(|n| (b_base + n * S, second(300))).collect();
    let a_bytes = seg_of(AVCC_A, &src_a);
    let b_bytes = seg_of(AVCC_A, &src_b);
    env.put(1, Tier::Hot, T0, a_bytes.clone(), 3_000);
    env.put(2, Tier::Archive, T0 + 10_000, b_bytes.clone(), 3_000);
    let resp = env.clip(T0 + 1_000, T0 + 12_000).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let heads = resp.headers().clone();
    assert_eq!(
        hdr(&heads, "wardenlens-clip-segment-map"),
        Some(&*format!("0@{},2000@{}", T0 + 1_000, T0 + 10_000))
    );
    assert_eq!(
        hdr(&heads, "wardenlens-clip-end-ms"),
        Some(&*(T0 + 12_000).to_string())
    );
    let body = bytes_of(resp).await;
    assert_eq!(
        hdr(&heads, "content-length"),
        Some(&*body.len().to_string())
    );
    let parsed = parse(&body);
    assert_eq!(
        parsed.frags,
        vec![
            (0, true, 1, 2),
            (S, true, 2, 3),
            (2 * S, true, 3, 1),
            (3 * S, true, 4, 2)
        ]
    );
    assert_eq!(u64::from(parsed.mvhd_ticks), 4 * S);
    let fields = init_fields(&body[..parsed.init_len]).unwrap();
    let (mehd_at, wide) = fields.mehd_duration.unwrap();
    assert!(wide);
    assert_eq!(
        u64::from_be_bytes(body[mehd_at..mehd_at + 8].try_into().unwrap()),
        4 * S
    );
    // The init is A's, byte for byte, apart from the two durations.
    let src_init = fragment_table(&mut SliceSource(&a_bytes), None)
        .unwrap()
        .init_len;
    assert_eq!(parsed.init_len, usize::try_from(src_init).unwrap());
    // Every mdat of the output is the source's, byte for byte.
    let out = fragment_table(&mut SliceSource(&body), None).unwrap();
    let mdat = |bytes: &[u8], entry: &wardenlens_core::mp4box::FragmentEntry| {
        let at = usize::try_from(entry.offset + entry.moof_len).unwrap();
        bytes[at..at + usize::try_from(entry.mdat_len).unwrap()].to_vec()
    };
    let ta = fragment_table(&mut SliceSource(&a_bytes), None).unwrap();
    let tb = fragment_table(&mut SliceSource(&b_bytes), None).unwrap();
    let want = [
        mdat(&a_bytes, &ta.fragments[1]),
        mdat(&a_bytes, &ta.fragments[2]),
        mdat(&b_bytes, &tb.fragments[0]),
        mdat(&b_bytes, &tb.fragments[1]),
    ];
    for (index, expected) in want.iter().enumerate() {
        assert_eq!(
            &mdat(&body, &out.fragments[index]),
            expected,
            "fragment {index}"
        );
    }
}

// ---- segments a clip does not use ------------------------------------------------------------

/// The 33rd segment is opened only to learn that there is more. Its archive being down must not
/// turn a clip of the first 32 (`max_segments`) into a `503`.
#[tokio::test]
async fn an_unavailable_probe_segment_does_not_fail_a_clip_of_32() {
    let e = env();
    for i in 0..33u64 {
        let start = T0 + i64::try_from(i).unwrap() * 1_000;
        let tier = if i == 32 { Tier::Archive } else { Tier::Hot };
        e.put(i + 1, tier, start, seg(AVCC_A, 1), 1_000);
    }
    e.files.archive_up.store(false, Ordering::SeqCst);
    let resp = e.clip(T0, T0 + 33_000).await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "a segment the clip never uses failed it"
    );
    assert_eq!(
        hdr(resp.headers(), "wardenlens-clip-truncated"),
        Some("max_segments")
    );
    assert_eq!(parse(&bytes_of(resp).await).frags.len(), 32);
}

/// A segment after a codec change is never part of the clip, but the listing carries no codec, so
/// an unreadable one cannot be known to be a different codec: the request fails with the mapping
/// of the first segment (503 for an archive that is down), never a clip cut under a guessed
/// `codec_change`. (Controller ruling, #308 round 2: this test's expectation was changed from
/// `200 codec_change` to `503` and no body.)
#[tokio::test]
async fn an_unavailable_segment_after_a_codec_change_fails_the_request() {
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 2), 2_000);
    e.put(2, Tier::Archive, T0 + 2_000, seg(AVCC_B, 2), 2_000);
    e.files.archive_up.store(false, Ordering::SeqCst);
    let resp = e.clip(T0, T0 + 4_000).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(resp.headers().get("wardenlens-clip-truncated").is_none());
    assert_eq!(body_string(resp).await, r#"{"error":"unavailable"}"#);
    assert_eq!(e.files.open_handles(), 0);
}
