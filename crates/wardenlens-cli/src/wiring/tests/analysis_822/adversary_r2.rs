//! Round 2 attacks on #822: the replacement of an attempt for a viewer, and what is left after a lease was given up.

use wardenlens_core::live::{LiveSource, Mode, Stream};

use super::adversary::{Answer, crashing, rig};
use super::*;

/// As a real decoder: the pictures of a fragment come out with the next one, and the last ones after the input ended.
const HOLDS_BACK: &str = r#"held=-1
while dd bs=65536 count=1 of="$dir/chunk.$$" 2>/dev/null && [ -s "$dir/chunk.$$" ]; do
  held=$((held + $(grep -ao moof "$dir/chunk.$$" | wc -l)))
  while [ $held -gt 0 ]; do head -c 576000 /dev/zero; held=$((held - 1)); done
done
head -c 576000 /dev/zero
echo done >> "$dir/flushed""#;

/// The last pictures of the decoder come after the lease was given up. They must not make the camera look analysed, or
/// nearly so, for the whole rest. `seconds` of video come before; `lose` makes the analysis give up.
async fn last_pictures(seconds: u32, before: State, why: &str, lose: impl FnOnce(&mut Lockstep)) {
    let log = ThreadLog::start();
    let decoder = FakeDecoder::new(HOLDS_BACK);
    let mut camera = Lockstep::then_refused(&decoder, IngestError::AuthRejected);
    // It is a fragment behind.
    camera.send();
    for _ in 0..seconds {
        camera.second().await;
    }
    camera.bench.until(before).await;
    let analysed = log.matching(&["INFO", "is analysed"]).len();
    lose(&mut camera);
    let child = Path::new("/proc").join(&decoder.starts()[0]);
    eventually("the child ends", || async { !child.exists() }).await;
    assert!(decoder.path("flushed").exists(), "it was not killed");
    eventually("its end is heeded", || async {
        !log.matching(&["DEBUG", "decoder session ended"]).is_empty()
    })
    .await;
    // The rest lasts a minute at least.
    for _ in 0..5 {
        assert_eq!(camera.bench.sub.leases(), 0, "{}", log.text());
        assert_eq!(camera.bench.state(), State::SourceDown, "{}", log.text());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let lines = log.matching(&["WARN", "is not analysed"]);
    assert!(lines.len() == 1 && lines[0].contains(why), "{lines:?}");
    assert_eq!(log.matching(&["INFO", "is analysed"]).len(), analysed);
    camera.bench.stop().await;
}

fn lose_main(camera: &mut Lockstep) {
    camera.bench.main.send_replace(DOWN);
}

#[tokio::test]
async fn the_last_pictures_of_a_decoder_do_not_hide_that_the_source_is_down() {
    let why = "the main stream was lost";
    last_pictures(7, State::Analysing, why, lose_main).await;
}

#[tokio::test]
async fn the_last_pictures_of_a_warm_up_do_not_hide_that_the_source_is_down() {
    let why = "the main stream was lost";
    last_pictures(2, State::WarmingUp, why, lose_main).await;
}

#[tokio::test]
async fn the_last_pictures_of_a_decoder_do_not_hide_a_refused_login() {
    let why = "refused the login";
    last_pictures(7, State::Analysing, why, Lockstep::end_stream).await;
}

/// The decoder fails when its video is taken away. That is not why the camera is not analysed.
#[tokio::test]
async fn a_decoder_that_fails_after_the_lease_is_gone_is_no_new_reason() {
    let log = ThreadLog::start();
    let decoder = FakeDecoder::new(&format!("{LOCKSTEP}\nexit 7"));
    let mut camera = Lockstep::new(&decoder);
    camera.second().await;
    lose_main(&mut camera);
    eventually("its end is heeded", || async {
        !log.matching(&["DEBUG", "decoder session ended"]).is_empty()
    })
    .await;
    assert_eq!(camera.bench.state(), State::SourceDown, "{}", log.text());
    assert_eq!(log.matching(&["WARN", "is not analysed"]).len(), 1);
    camera.bench.stop().await;
}

/// The lease goes while the launcher still works, and then it says that no decoder can run. That is news.
#[tokio::test]
async fn a_decoder_that_cannot_run_is_said_even_after_the_lease_is_gone() {
    for (code, message, state) in [
        (120, "sandbox unavailable", State::SandboxUnavailable),
        (121, "program missing", State::DecoderMissing),
    ] {
        // It ends after its input does.
        let body = format!("cat >/dev/null; echo 'decode-child: {message}: test' >&2; exit {code}");
        let decoder = FakeDecoder::new(&body);
        let mut camera = Lockstep::new(&decoder);
        camera.send();
        eventually("the launcher works", || async {
            !decoder.starts().is_empty()
        })
        .await;
        lose_main(&mut camera);
        camera.bench.until(state).await;
        assert_eq!(camera.bench.sub.leases(), 0);
        camera.bench.stop().await;
    }
}

/// Hours of everything at once, then a camera that works. No viewer loses his session, the first one of a visit gets video
/// at once from a camera that has it, and the analysis comes back by itself.
#[tokio::test(start_paused = true)]
async fn after_hours_of_chaos_the_analysis_comes_back() {
    let id = CameraId::new("cam-a").unwrap();
    let mut visits = 0;
    for seed in 1..9_u64 {
        let mut random = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut roll = move |n: u64| {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            random % n
        };
        let calm = 2 * 3600;
        let answer = move |at: Duration| match (at.as_secs() / 7).wrapping_mul(seed * 2 + 1) % 13 {
            _ if at >= secs(calm) => Answer::Video,
            0..6 => Answer::Video,
            6 | 7 => Answer::LateVideo,
            8 => Answer::Refuse(IngestError::AuthRejected),
            9 => Answer::Refuse(IngestError::Rejected(453)),
            10 => Answer::Refuse(IngestError::OpenFailed),
            11 => Answer::Refuse(IngestError::UnsupportedCodec),
            _ => Answer::Hang,
        };
        let rig = rig(&crashing(), answer);
        rig.bench.main.send_replace(RUNS);
        let (mut viewers, mut left) = (Vec::new(), None::<Instant>);
        while rig.zero.elapsed() < secs(calm) {
            match roll(8) {
                0 => drop(rig.bench.main.send_replace(DOWN)),
                1..4 => drop(rig.bench.main.send_replace(RUNS)),
                4 | 5 => {
                    let is_first =
                        viewers.is_empty() && left.is_none_or(|left| left.elapsed() > secs(30));
                    let lease = tokio::time::timeout(secs(1), rig.bench.sub.acquire()).await;
                    let lease = lease.expect("a viewer waits for a lease").unwrap();
                    let now = rig.zero.elapsed();
                    let works = |at| matches!(answer(at), Answer::Video | Answer::LateVideo);
                    if is_first && works(now) && works(now + secs(3)) {
                        visits += 1;
                        let video = LiveSource::subscribe(lease.hub(), &id, Stream::Sub, Mode::All);
                        let video = tokio::time::timeout(secs(2), video).await;
                        assert!(
                            video.is_ok_and(|v| v.is_ok()),
                            "{seed}: no video at {now:?}"
                        );
                    }
                    viewers.push(lease);
                }
                _ => {
                    if viewers.pop().is_some() {
                        left = Some(Instant::now());
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(roll(40_000))).await;
            for viewer in &viewers {
                assert!(viewer.hub().closed_reason().is_none(), "{seed}: cut off");
            }
            assert!(rig.bench.sub.leases() <= viewers.len() + 1, "{seed}");
        }
        viewers.clear();
        rig.bench.main.send_replace(RUNS);
        // The longest rest, and the longest wait of the decoder.
        rig.at(calm + 900 + 75).await;
        assert_eq!(rig.bench.sub.leases(), 1, "{seed}: not analysed again");
        assert!(!rig.bench.is_over(), "{seed}");
        rig.bench.main.send_replace(DOWN);
        settle().await;
        assert_eq!(
            (rig.bench.sub.leases(), rig.bench.is_over()),
            (0, true),
            "{seed}"
        );
        rig.end().await;
    }
    assert!(visits > 20, "{visits}");
}
