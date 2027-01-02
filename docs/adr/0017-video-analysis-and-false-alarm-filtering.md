# 0017. Video analysis and false-alarm filtering

- Status: proposed
- Date: 2026-12-25
- Ticket: #813 (epic #812)
- Amends: ADR 0002 "Consequences" (connection budget: section 1 here), ADR 0003 "Decision" (decoding starts on the CPU, H.265 is not analysed: sections 1 and 2),
  ADR 0004 section 8 (new crate `decode`: section 2 here), ADR 0013 section 8 (the image gains the decoder: section 2 here),
  ADR 0007 sections 1, 4, 5, 8, 9 and 12 (the verdict: sections 6 to 8 here), ADR 0014 section 4.7 (one more pinned child process: section 2 here),
  ADR 0008 sections 1 and 10 (the sub session of an analysed camera is held whenever the camera serves it; no recap of a filtered event: sections 1 and 7 here)
- Reserved for later: ADR 0018, recognition on the GPU (section 11 here is only the hook)
- Amended by ADR 0019 (#845): sections 1 (the analysis can also raise events), 5 (R4 for events raised only by the analysis, two more cases of doubt), 6 (lost video and the crash window for these events) and 9 (settings per camera); ADR 0019 sections 3, 4 and 6
- Amended by ADR 0022 (#948): sections 4, 5, 6 and 8 and risk 7 (a camera that turns: nothing is hidden or learned outside its normal view); ADR 0022 section 6.
- Amended by #911 (2026-12-30): section 12 (an admin marks a false alarm, switches rules off, starts the learning over), with the sentences of sections 4 to 9 that it changes
- Amended by #942 (2027-01-01): a fourth kind of area, "not watched" (section 4, "Cells that are not watched"), and the filter reason `not_watched` (section 6), with the sentences of sections 5 to 10 and of the residual risks that they change

Cameras are never named. Results on real video are counts only. Each number comes from a command in Appendix A or from the source named beside it.

## Context

The cameras report motion for cloth and plants in the wind, for insects and rain close to the lens, and for lamps. Wardenlens only passes those events on, because nothing in it
decodes video. The owner ruled (2026-12-25, #812):

1. A false alarm is hidden from Recent; a "Show filtered" switch shows it with the reason. The 20 latest per camera are kept. Recording is never affected.
2. The mask is learned and applied automatically. The user sees it and can remove, add and lock areas.
3. Inside a learned area only the usual motion is ignored. What enters, leaves or is much larger still raises an event.
4. Mask and rules first, then recognition on the GPU.

This ADR adds one rule above all others: **fail open**. Any failure, gap or doubt leaves the event visible.

## Decision in short

| question | decision | section |
|---|---|---|
| Input | the sub stream, all the time, over the one sub session that live view also uses | 1 |
| Decoder | a small static ffmpeg as a child process, on the CPU, no GPU | 2 |
| Isolation | same container; the child locks itself in (Landlock, seccomp, limits) before it starts ffmpeg | 2 |
| Picture model | 320x240 at 5 fps, running background, 32x24 cells | 3 |
| Mask | places that kept moving in 6 different hours, spread over more hours than one day's activity; people passing, coming near or large do not train it | 4 |
| Verdict | `real` needs one good reason and is final; `filtered` needs evidence for one named reason and no doubt, also later | 5 |
| Timing | the event is stored and sent at once as `pending`; the verdict follows as an update | 6 |
| Recent | holds a pending motion card back for at most 1.5 s | 7 |
| Corrections | an admin marks events, switches rules off and starts the learning over; R0 and R1 hold in every case | 12 |

## 1. Input and camera connections

> Amended by ADR 0019 (#845): the analysis can also raise events (ADR 0019 section 3).

| option | result | verdict |
|---|---|---|
| **sub stream, continuous** | five streams cost 10.7 % of one core; background always warm; the verdict is mostly ready when the event opens (section 10) | **chosen** |
| sub stream only around an event | the session may take 8 s to start (ADR 0008 section 1) and the background needs 5 s more: no verdict inside R7 | no |
| main hub around an event | no extra connection, but the hub keeps about 3 s before the current GOP, less than the 5 s warm-up | no |
| main stream, continuous | 21.0 %, 21.6 % and 11.7 % of a core for three single main streams | no |
| main stream, keyframes only | 9.2 %, 6.5 % and 5.8 %, for one picture per GOP: too few to follow motion or see a streak | no |

- The analysis is an ordinary subscriber (`LiveSource::subscribe(camera, Sub, All)`) and holds the `SubLease` as long as it runs. Live view joins the same hub. An in-process
  subscriber takes no permit of ADR 0008 section 7.
- **Connections per analysed camera: two RTSP sessions (main and sub), always, plus the event channel if the camera has one.** Before: one, and the second on demand. ADR 0002
  measured two clients per camera; a second session held for days is not measured (risk 1).
- **The other users of the camera come first** (#822). So the lease is not held at every moment:
  - The analysis asks for the sub stream only when the main stream has run for 10 s, and gives its lease back when the main stream is lost: a camera with room for one session
    gives it to the recording. It then rests 1 minute, doubling to 15 with each loss of the main stream. Only an hour with both streams makes that rest 1 minute again: if the
    second session is what makes the camera drop the main one, the gaps in the recording become rare.
  - No video in 30 s, a refused session, or the third break without 5 minutes of video in between ends the lease too. The rest is 1 minute, doubling to 15, and 1 again after 5
    minutes of video without a break.
  - A refused login or session ends the lease **whenever it comes**, also long after the start and while the decoder waits: one attempt, not a row of them. A refused login, a wrong
    codec, B-frames and a refused sandbox rest 15 minutes at once. A decoder that does not exist gives the lease back as well.
  - Two failed connections in a row end the lease as well, also if the camera closes them without an answer or does not answer: some cameras do that after a wrong password. The
    event sources have the same limit (ADR 0012 section 5.4). The growing rest follows. A connection that opens sets the count back. That is at most 14 attempts in the first hour
    and 8 in each later one.
  - When only the decoder restarts, the lease is kept.
  - **The login guard of the event sources (ADR 0012 section 5.4) is not used**; it is part of the vendor drivers. The event source and the sub stream of a camera therefore count
    refused logins apart. The sub stream adds one at once and then at most 4 an hour, and none if the password is wrong from the start, because then the main stream does not run.
- **A viewer gets what he would get without the analysis** (#822). He never waits for a rest. If he is the first one since the linger time and the session of the analysis has no
  video at that moment, he gets a new session at once instead of the rest of its attempt or backoff. A session with video is never cut. This is one new
  session per linger time at most, as many as viewers alone can start. After a refused login his session also tries again every few seconds until the linger time after him is
  over, as before this ADR. **One limit:** a connection that has gone silent without an error counts as one with video until the idle timeout of 10 s, and who comes in that time
  joins it: he sees the last pictures, and the new connection comes up to about 12 s later.
- **No verdict, so every event is shown:** no sub stream configured, a codec other than H.264 (H.265 included), B-frames, or a camera whose sub session is down. The analysis
  state names the cause (section 9).
- A camera without an event channel gets no events from this ADR. The analysis judges events, it does not raise them.

## 2. Decoder and isolation

| decoder | five sub streams | memory | delay, frame in to picture out | verdict |
|---|---|---|---|---|
| **ffmpeg 8.1.4, minimal static build, child** | 10.7 % of a core | at most 35 MiB per child, 156 MiB in all | median 121 ms, p95 137 ms | **chosen** |
| the same inside the sandbox below | 9.9 % | at most 34 MiB, 142 MiB in all | median 121 ms, p95 136 ms | **chosen** |
| distribution ffmpeg 8.0.1 (this host), child | 11.4 % | at most 58 MiB, 284 MiB in all | median 121 ms, p95 145 ms | larger, see below |
| OpenH264 crate 0.9.10, in process | 3.6 % and 7.1 % for two of the streams, without scaling (static ffmpeg with scaling: 1.6 % and 2.7 %) | 15 to 17 MiB | not measured | C++ in the process that holds the key; its README promises the Constrained Baseline profile only, our cameras send High (ADR 0002) |
| NVDEC through ffmpeg, child | 9.4 % | at most 132 MiB, 654 MiB in all, plus GPU memory (about 70 MiB per stream, ADR 0003) | median 201 ms | saves no CPU at this size, needs the GPU |

**The build.** One Docker stage builds `ffmpeg-8.1.4.tar.xz` (sha256 `8155bdaf6640bfcec206d543a152832d1737a225eb64edf7d9e4f912f0f04bac`, signature by the FFmpeg release key `FCF9
86EA 15E6 E293 A564 4F10 B432 2F04 D676 58D8` checked on 2026-12-25) with the flags in Appendix A: the H.264 decoder, the MP4 reader, scaling and the `pipe` protocol, nothing
else. The result is one static file of 4.6 MiB (built in the image; 6.1 MiB with the compiler of the measuring host), LGPL-2.1-or-later, at `/usr/local/libexec/wardenlens/ffmpeg`. The Ubuntu 24.04 package was the alternative: `ffmpeg`
7:6.1.1-3ubuntu5 needs 182 packages, 382 MiB installed, is built with GPL parts, and had no entry in `noble-updates` or `noble-security` on 2026-12-25 while upstream had released
6.1.7.

**Isolation.** A child in the service container runs as the uid that can read the vault key and write the recordings.

| option | key and recordings out of reach | what the user operates |
|---|---|---|
| child with resource limits only | no: same uid, same files | nothing |
| second container (no network, secrets or volumes) | yes | a second service, a shared socket volume, start order, and both again in staging, promote and rollback (ADR 0013) |
| **child that locks itself in** | **yes, measured** | **nothing** |

`wardenlens decode-child` is an internal subcommand of the same binary. It limits **itself**, then replaces itself with ffmpeg through `CommandExt::exec`. Every call is a safe
function, so the crate stays under `forbid(unsafe_code)` and needs no `pre_exec`. It runs **before a runtime, a thread, the configuration or a key exists**, in this order:

1. refuse to start as root, or if a descriptor above 2 is open (Landlock does not cover open files);
2. nice 15, and one core: the last one the process may use, the same for all decoders;
3. limits: address space 512 MiB, core 0, file size 0, 16 open files, and **tasks**: the threads of this uid that `/proc` shows now, plus 256 (`RLIMIT_NPROC`; ffmpeg needs about
   10). It is checked only when this child starts a thread; the service has no such limit. The kernel counts per user, so decoders that start together share the 256: about 25
   have room. One that finds none ends, and its next start counts the others. If the count cannot be read, the child does not start;
4. Landlock ABI 6 as a hard requirement (it also sets `no_new_privs`): the only file is the ffmpeg executable; no TCP; no signal to a process outside;
5. seccomp as a **pass-list** of the 26 calls the pinned ffmpeg makes or may need (`PASS` in `sandbox.rs`), and five with a condition: `prlimit64` only for itself (pid 0),
   `clone` only with `CLONE_THREAD`, `fcntl` only `F_GETFD` and `F_SETFD`, `prctl` only for the thread name, `clone3` answers `ENOSYS` so that the C library uses `clone`.
   Everything else is `EPERM`: files, sockets, processes, shared memory, and the limits, priority or scheduling of anybody;
6. empty environment; stdin, stdout and stderr are pipes. The service reads stderr, keeps at most 4 KiB, escapes control characters and logs one line per child end. After 1 MiB
   of stderr it kills the child (`decoder_failed`); a damaged stream wrote 19 KB.

The call numbers are x86_64 only; any other target reports `sandbox_unavailable`. `probe.c` in place of ffmpeg tried 36 ways out (files, `/proc`, memory, signals also through
`fcntl`, limits, scheduling, sockets, shared memory, `fork`, 600 MiB): all refused. It got one core and no thread above its limit. All decoders together can fill
that one core: a process of normal priority that stays on it keeps 31 % beside 65 spinning threads and 11 % beside 256, with pauses of up to 92 ms. The other cores are not
touched, and the threads of the service may move there; on a host with one core they cannot.
ffmpeg decoded five good clips and a damaged one to the same bytes inside and outside. Landlock ABI 6 needs Linux 6.12; Docker's default seccomp profile allows the Landlock calls
(moby `profiles`, `seccomp/default.json`, read 2026-12-25). `scripts/docker-selftest` passed in the image on
2026-12-28 (Linux 7.0). In a container `/proc` shows only the container, so processes of the same uid outside it can use up the 256. `compose.yaml` also gets a `pids_limit` (docker task). **If a step fails, ffmpeg is not started**, the state is `sandbox_unavailable`, and every
event is shown.

**On an ffmpeg update** the list is traced again (`strace -f`), and `scripts/docker-selftest` decodes a good and a damaged clip and runs the probe inside the sandbox of the new
image, so a missing call or a hole fails the build check. The strace test of ADR 0014 section 4.8 must see no inet socket from this child.

**Contract of the crate `wardenlens-decode`** (depends on `core`; only `cli` depends on it):

| point | rule |
|---|---|
| command | no shell, absolute path, the fixed argument list of Appendix A; no camera address, credential or text |
| input | init segment, then fragments, written one at a time. A slow child makes the subscription `lagged`, which ends it (ADR 0008 section 1). A fragment is never left out of the middle, since that would damage every picture up to the next keyframe |
| output | frames of exactly 115,200 bytes (320x240, yuv420p). Frame `k` shows media time `k/5` s; it carries the arrival time of the newest fragment at or before that. Two frames are queued at most, then the reader waits |
| ends | distinct errors: program missing, sandbox unavailable, exited (status 0 too: a damaged stream ended ffmpeg early with status 0), killed, over 1 MiB of stderr, no first frame in 10 s, no frame for 5 s while fragments arrive, short frame, a frame in more than 1024 reads (ffmpeg needs 2 to 3; single bytes would cost the service CPU time), frames ahead of the video that was fed, output closed while the child goes on. Not the decoder's fault, and named so: no subscription, the subscription ended, the video went silent before the first frame, an error of the system |
| restart | after every end: kill, reap, wait 1 s doubling to 60 s; back to 1 s after 60 s of frames. Dropping the handle kills and reaps |
| gap | a marked frame starts a new warm-up, since ffmpeg repeats pictures where it has none, and repeats must not count as "nothing moved". Marked are: every frame up to the first one after a step of over 1 s, or backwards, in media or arrival time; frames of video that gained over 1 s on its arrival time (join burst, backlog after a stall), until it gains at most 0.2 s in a second; frames that come out over 1 s later than the least delay of the last 25 frames, until the delay is within 0.4 s of it (video that cannot be decoded); every frame with a delay of over 3 s; **damaged** frames, next row |
| damaged | ffmpeg conceals a damaged slice with the last picture, on time, so no clock shows it. Its error text does (`-loglevel repeat+error`: equal messages are written too). A frame is damaged from an error on, until 1 s after the newest video fed by then. ffmpeg writes the error before the frame. When a frame was read, the service asks the kernel what waits in the pipe of stderr, so the order of the two pipes does not matter; text that came just after the frame marks it too, which is safe. A camera whose video always makes ffmpeg complain has only damaged frames: no warm-up ends, every event is shown, and the frames say `damaged`, so the state can name it. After 1 MiB of text the session starts again |
| delay | the start of the newest fragment fed, less the media time of the frame. The pinned 8.1.4 has 0.20, 0.13 and 0.12 s at 5, 15 and 25 pictures per second (synthetic clip, in the image). ffmpeg 8.0.1 of a distribution has 0.3 to 1.0 s, a value that differs from start to start, and up to 1.8 s at one. A busy host or a slow consumer adds to it; a new steady delay is normal after 25 frames, but above 3 s in all no warm-up ends and every event is shown |
| not marked | video lost without an error: up to about a second, and up to 7 repeats (1.4 s) at the end of a longer stretch; video at up to 1.25 times its pace. Damage without an error, measured with ffmpeg 8.0.1 on a synthetic clip: one flipped bit in one picture gave no error in 28 of 60 cases, 10 bits in 49 of 60, and then the picture was wrong, not still. If a camera leaves out whole slices without a gap in RTP, there is no error either, and that part of the picture can stand still (at most 8 frames, 1.6 s, seen by the adversary in round 3 of #816 with ffmpeg 8.0.1 and a synthetic clip with 4 slices per picture). In 10 s of damage in every picture (26 kinds, 5 and 15 fps) at most 4 frames in a row (0.8 s) showed nothing new without a mark. A stream made on purpose of valid still pictures cannot be told from a still scene |

Tests use small fake programs. The test with a real decoder is skipped with a message when ffmpeg is absent, and fails instead when `WARDENLENS_REQUIRE_DECODER=1`.
`scripts/docker-selftest` always runs the real file in the sandbox, in the image, without a GPU.

**GPU access: none in this step.** `compose.yaml` already reserves the GPU and the image is based on a CUDA image; both were put there for ADR 0003 and nothing uses them today.
They stay for step 2. A host without an NVIDIA GPU can delete the `deploy:` block and loses nothing from this ADR.

## 3. Frames, background and cells

Per frame, on the luma plane: 3x3 mean `b`; difference `d = b - g` to the background `g`; subtract the median of `d` (removes an even brightness change); a pixel has changed if
`|d - median| > 10`; then `g += r * d`.

| constant | value |
|---|---|
| frame rate, size | 5 fps, 320x240 |
| cell | 10x10 pixels, 32x24 = 768 cells; **active** when at least 20 of its 100 pixels changed |
| `r` | 0.2 during warm-up, then 0.03 |
| warm-up | 25 frames (5 s) at a start, gap or size change; 15 frames (3 s) after a light step or mode change |
| **light step** | more than 384 cells active (half the picture) in one frame. The background becomes the current frame |
| **wide change** | more than 115 cells active (15 %) but no light step |
| **infrared** | mean of `|U-128|` and `|V-128|` at most 1.0; **day** from 2.0; between them the last mode stays. A **mode change** is treated as a light step |
| **plain picture** | the 768 cell means have a standard deviation below 5 or a mean below 20 (covered or blinded lens) |

Frames of the 25-frame warm-up are not valid: they neither judge nor train. The 15 frames after a light step do not train either, but they are valid: they keep the lease of
section 6 and are watched (R0). The grid code uses 1.2 % of a core per camera (prototype), about 6 % for five; with decoding about 17 % of one core. The limits for chroma and for
a plain picture come from synthetic video only: `wardenlens analysis measure` reports under `pictures` how near real ones come to them. A wrong mode only uses the other mask version or leaves a streak visible.

**Track.** Blobs are groups of active cells that touch, diagonals included. Blobs that lie at most one cell apart in frames at most 3 apart belong to one track. Frames with a
wide change or light step add no blobs, and a light step ends all tracks. A track is **ended** when it had no blob for more than 2 frames.

## 4. The learned mask

> Amended by ADR 0022 (#948): the mask of a camera that turns is used and trained only while it is proved to show its normal view (ADR 0022 section 6).

One mask per camera and mode (day, infrared). All times here count **analysed time** (valid frames) of the camera, with one counter for both modes, not the clock: a **slot** is
300 s, an **hour** 12 slots, a **block** 8 hours. A clock jump or a camera that is switched off therefore changes nothing. A slot with a mode change trains neither mask, nor does one with more than 128 tracks at a time.

- **Passing track:** one of: its centre moved at least 4 cells; its largest blob has more than 24 cells; it has at least 9 frames and its median size in the first and the last
  third differs by a factor of 3 (or of 1.7 if the centre moved at least 2 cells), the larger being at least 6 cells. A track over a slot end is cut there, but what it did before
  still counts.
- **Chain:** a track continues an earlier one if it begins at most 15 frames after that one ended, and one of these holds:
  - its centre is at most 3 cells from where that one ended, or from where that one would be by then at its own average speed (if it had at least 3 frames). If that one is still
    seen, its centre at that frame counts instead;
  - it begins at most 5 cells ahead of the edge where that one was seen last, in the direction in which its centre had moved by at least half a cell, and at most 3 cells aside. That
    one must not have stayed for more than 15 frames after this one. Behind a post only the edge tells how far somebody has come.

  Only tracks of at least 2 frames form chains, so that insects and rain do not stop the learning of cloth. If the centres of a chain span at least 4 cells, all its tracks pass. This catches walkers who
  are not seen in every frame. A passing track never trains; its cells, grown by one, are *crossed* in this slot.
- **Hit:** a cell that is not crossed and was active in at least 4 different 10 s windows of the slot, in tracks of at least 3 frames that do not pass. `z = max(peak, 0.9 z + 0.1
  peak)` is its usual size; `peak` is the largest blob that covered it in this slot, `z` starts at 0.
- **Hour with motion:** at least 3 of its slots hit the cell. Each cell counts them per block, for the running block and the 41 before it (14 days).
- A cell **enters** when these counts sum to at least 6 and the first and last block with motion are at least 3 blocks apart. The two hours are then at least 17 hours apart, so
  16 hours of work or play in one place on one day never train it.
- A cell **leaves** when 90 whole blocks (30 days) have passed without an hour with motion. Nothing else removes it: quiet hours, calm days and motion elsewhere do not.

**How long it takes.** A place that moves 6 or more hours a day enters about 17 to 25 hours after it first moves; one that moves 3 hours every evening, on the second evening. In
the data the two learned places moved in 3 of 41 and 8 of 34 sampled hours of the week before, about 1.8 and 5.6 hours a day: **about 3 to 4 days and about 1 to 2 days**. Each
mode needs its own 6 hours, so what moves only at night needs two nights, not more. A place that moves less than 6 hours in 14 days is never learned. Who does not want to wait
adds the area by hand: that works at once. **Not learned:** plants or hedges with several branches that move at the same time, or plants up to about 7 cells apart, since the
wind seems to travel from one to the next. A place that moves on and on without a pause of 3 s is not learned either after somebody has walked
through it, until it rests once: his way belongs to its track. Their events stay visible; an area added by hand works there. The replay task measures how common this is.

| traffic, repeated in 3 slots of 7 hours over 30 hours (`learn_check.py`) | learned |
|---|---|
| crossing, also when the walker is seen in only 3 to 6 of 10 frames, in a fixed rhythm or not, up to 8 times per slot; persons 2 to 4 cells wide behind a row of posts that hide 1 to 4 cells, 5 times, except when hidden for over 3 s or seen through slits of 1 cell | no |
| approaches that were tested: from 1x2 to 4x11 cells in 15 s, 1 to 4 per slot, also back again; one of 45 s; the whole way from 18 to 4 m, 4 per slot | no |
| end-on paths that were tested: persons growing from 2x3 to 3x5 or 2x4 to 3x6 cells, up to 4 per slot; a near person (5x14, 4x12 cells) on a visible path of 10 to 12 cells; a 5-cell doorway | no |
| a visitor who stands at the door for 10 to 40 s; who walks in and stays 23 minutes, moving all the time | no |
| cloth beside a path that is crossed in every slot | yes, without the crossed cells |
| **a gap of 3 cells, 4 times per slot; a row of posts that hide 5 cells or more, 5 equal walkers; boards with slits of 1 cell that hide 3, 5 equal or 8 different walkers; equal walkers on a full diagonal behind posts that show 3 cells and hide 4; somebody at 0.2 cells per frame who is lost for over 3 s at a time, 8 times; only the stretch from 9 to 5 m, straight to the camera, from 3 times; somebody working in one place; far away and end-on, 1x3 to 2x4 cells** | **yes**, residual risk 3. Not after one hour or one day of it |

**How far a chain reaches** (#818, the tests of `core::motion::mask` and an experiment with them; walkers at 0.3 to 1.2 cells per frame, 4 or 8 per slot, all with the same rhythm;
*hidden*: all of the next 6 persons stay inside the grown mask).

| reach | walkers seen in 2 to 6 of 10 frames: hidden | equal walkers behind 9 kinds of posts, 5 per slot: hidden | plants that are learned |
|---|---|---|---|
| 3 cells | 14 of 40 | 3 | single; two or three 5 cells apart; hedges of 4 and 12 cells with a moving branch every 7 s |
| 5 cells | 8 of 40 | 0 | single; only the hedge of 4 cells; no cloth among 1.5 insects a second (learned with 3 cells) |
| **3 cells, also from the expected place** | **0 of 40** | **1** (3 cells visible, 4 hidden) | single; the same hedges as with 3 cells; not the plants 5 cells apart |
| 5 cells, also from the expected place | 0 of 40 | 0 | single; only the hedge of 4 cells |

A walker has a direction and a hedge has none, so the expected place finds the walker without joining more branches. These walkers were 2 cells wide. Somebody who is wider than a
post is in the next gap before he has left this one, which this rule does not see. So the chain also looks at tracks that are still seen, and at edges (hidden persons; 5 per slot;
9 kinds of posts with 2 to 5 cells visible and 1 to 4 hidden; persons 2, 3 and 4 cells wide):

| rule | equal persons, of 216 | different persons, of 648 | 1 cell visible, 1 hidden: equal of 24, different of 72 | hedge of 4 cells, of 12 cells: learned cells | two plants are learned from |
|---|---|---|---|---|---|
| the third row above | 87 | 46 | 16, 26 | 16, 30 | 7 cells apart |
| also tracks that are still seen | 39 | 0 | 0, 0 | 16, 14 | 7 |
| also 5 cells ahead of the edge | 2 | 0 | 16, 26 | 16, 13 | 8 |
| both, 4 cells ahead | 18 | 0 | 0, 0 | 16, 5 | 7 |
| **both, 5 cells ahead** | **2** | **0** | **0, 0** | **16, 5** | **8** |
| both, 6 cells ahead | 2 | 0 | 0, 0 | 16, 5 | 9 |

The column of the hedges is one run by chance: it compares the rules and says little about the number of cells. With the chosen rule and 12 slots of a hedge of 12 cells, 8 runs learned
10 to 27 cells when a branch of 2x2 cells moves every 7 s on average (the kept test), 16 to 25 at every 9 s, and 0 to 6 at every 5 s.

The 2 are slow persons whom a post hides for over 3 s. Cloth among 0.5 and 1.5 insects a second is learned with every rule: 12 and 10 of 12 slots train it with the first, 10 and 10
with the chosen one. Drawn as pictures and run through the analyser, 18 of 120 equal persons were hidden before and 2 are now, both behind posts that hide 5 cells. **The order of
the choice:** a person is not hidden, then cloth and the small hedge are learned, then the rest. So plants 7 cells apart and part of a wide hedge are given up; they only stay
visible. The rules were not measured on the labelled evening; there chains made no difference (section 10).

Tracks that touch the edge of the picture may train: leaving them out costs 28 of 47 filtered events, because the cloth hangs at the edge.

**Effective mask.** `E = grow((learned - not watched) + added) - removed - locked - not watched`; `grow` adds the 8 neighbours inside the picture. The mask of the current mode is used.

| user area | effect |
|---|---|
| **locked** | never in `E`, whatever is learned or added; learning goes on unseen |
| **removed** | what was learned there is reset at once, and nothing is learned there for 42 blocks (14 days). Then the mark disappears and learning starts from zero |
| **added** | in `E` at once. Until one of its cells has been hit, their usual size `z` is half the cells of the connected added area, at least 3; after that see below. What was measured counts for 90 blocks after the last hit of at least half that size |
| **not watched** (#942) | never in `E`, and no rule sees what moves there: next paragraph |

**Cells that are not watched (#942).** A road with cars, or ground of a neighbour. The other areas cannot do this: who crosses an added area moves too far (R0) or leaves it (R1).

- **The judge cuts these cells out of every frame before any rule looks at it,** as if they had never moved. What is left of a blob is joined to blobs and tracks anew, so a car that
  drives on beyond the area is judged by its part outside, and a person beside the road is judged as if the road were empty. Without such cells every verdict is what it was before.
- **An event is `filtered`, `not_watched`,** if in at least 3 of its frames at least 2 of these cells moved (1 cell for the events of ADR 0019 that need only one) **and** R0, R1, R2 and R4 found nothing in the rest. Motion nowhere at all stays `none`: it proves nothing.
  Only the frames from the start of the event less 0.4 s count for this, not the look-back: a car that was gone before says nothing about an event in which nobody sees anything.
  Every doubt that does not come from cells stays one: missing frames, the warm-up, light steps, a late answer, and a wide change of over half the picture, for which the whole frame counts.
- **Who reaches from there into `E` is doubt (R0).** After the cut, nothing would show that somebody in a hedge came from the road and how far he walked. So a frame in which one blob of the whole picture has a cell that is not watched and a cell of `E` makes the event `none`, as 3 cells outside do.
  That holds however much moves: a frame with more than 115 cells has no blobs of its own, so they are made from its cells here. It counts as long as a way does, 10 to 15 s before the look-back of an event, because without the cut R0 would know the way for so long.
  He need not be over the border in one frame. What moved on these cells in the last 10 to 15 s, and what came from there since, is remembered, and whatever moves in `E` within one cell of such a place came from there too: somebody in one step, in two pieces, unseen at the border for a while, or standing there until only his edges move.
  Something on watched ground beside the road that never rests, such as a bush, renews this memory once a car has touched it: if it stands within one cell of `E`, motion in `E` beside it is doubt until the bush has rested for 10 to 15 s. That shows more events, never fewer.
  If another method raises the events (ADR 0019), the same rule looks at what it and the running average see together, and finds `OnlyDetector`: doubt for the events of the analysis. Blobs that are too small for its sensitivity do not count.
  **The price:** a car that touches `E` is shown. `E` reaches one cell beyond what was learned, so this is every car on a road that is drawn up to a hedge. The page advises to leave a square between the two, or to draw the road over the edge of the hedge, which takes those cells out of `E`.
  **Measured in the scenes of the judge** (`how_many_passing_cars_are_shown`), for 60 passing cars that stay on the road, 2 to 24 cells long and from 0.5 to 8 cells per frame: beside a hedge that moves right at the road 30 are shown, all that touch it; with one free row, or a hedge at rest, none. If the camera reports a car 1 s after it came, 7 of the 60 are
  shown, and after 2 s 19: the fast ones, which are gone by then.
  **The wind after a car** (`how_many_cars_make_the_next_wind_an_event_that_is_shown`): if the hedge moves 4 s after one of 70 cars, 10 of which reach a row over the road, that event is shown after 40 of them beside a hedge right at the road, and after 10 with one free row. 9 s later it is 30 to 38 and 6 to 10, 18 s later none.
- **They teach nothing** and do not count for the quarter of section 5. What was learned there before is kept but not used, and counts again when the mark is taken away. They hold by day and in infrared, over a restart and a start-over that keeps the areas; `learn-again` deletes them with the others.
- **At least 77 cells, a tenth of the picture, must stay watched;** a `PUT` with fewer is 400, and the UI says so before. Above 384, half of the picture, it warns.
- **A change of these cells is doubt** in the frame in which it happens: the events of that moment, and those that open in the next 3 s, are shown.
- **The edge.** What passes at the edge reaches over it. In the scenes of the judge 2 cells beyond the area in 3 frames show the event, and single cells, or 2 cells in 2 frames, do not. The area is not grown for this, because nobody would know where it ends: the page advises to draw it one square
  larger than the road. **The light of headlights** on the watched part is motion there and is shown.

**Storage.** Per mode and cell: 42 block counts of 4 bits, `z` with 16 bits, the blocks since the last hour with motion, the count of the running hour with 4 bits, the blocks since `z` was renewed with 7 and the largest smaller hit since then with 4 bits, and whether the cell is learned: 26 bytes, so
39,936 for both modes, plus a 16-byte header with format version, block, hour, slot and a check sum. The limit is 48 KiB. Version 1 did not know when `z` was renewed (25 bytes); it is still read (#917, below). User areas (two bitmaps, the block of removal per cell, the switches of
sections 8 and 12, a revision, and a bitmap per mode of the learned cells that are *new since an admin last looked*) have a limit of 4 KiB and their own column. Saved at most once per
slot, when something changed or an hour ended, and at a clean stop. After a restart the mask works as soon as the 5 s warm-up is over; a crash loses what came after the last save: at most one slot of something new, and up to an hour of counted quiet time. Damaged,
oversized or unknown bytes are logged once and learned again. Removing a camera deletes its mask, because a camera added later may look elsewhere; so does a change of its address or stream (below).

**The user areas in detail (#830).** They hold for both modes, and a cell has at most one mark.

- **The 42 blocks** begin with the block of the removal, as for the hours with motion. A date after the present block counts as made now, because a learned mask that was damaged starts its blocks again; so no
  mark lasts longer. A cell that is still removed in the next edit keeps its date.
- **A page that was left open** does not begin a removal anew. The stored areas remember the removals that ended since the last
  `PUT` (one more bitmap beside the block of the cell), and a `PUT` drops those that had not ended in its `read_in_block`. A removal
  that the user makes after a page was read in a later block begins as usual (#831).
- **Usual size,** for each mode by itself: a cell that was hit has what was measured there. The first hit ends the default for the whole connected area: its other cells have the largest size measured in
  it, at least 3 and at most the default. A measured size stays over blocks and restarts, also where motion is too rare to be learned, for 90 whole blocks after the last hit of at least half that size (next point), until the area is removed or the learning starts over (section 12);
  without the mark it is forgotten at the end of the block. A locked cell has none, even if it is learned: it must not excuse somebody large beside it.
  **The cost:** a second, larger cloth in the same area is shown until a slot has trained it (5 minutes in which it moves in 4 windows of 10 s): with 4 cells measured, from 11 cells on. If it never
  moves that often, or has over 24 cells, it stays visible, unless it is drawn as an area of its own. **What is left:** in an area in which nothing was ever hit, somebody who stays inside and moves less
  than 4 cells is hidden up to twice the default (80 added cells: up to 80 cells), beside moving cloth too.
- **A size is gone after 90 whole blocks without a hit of at least half of it (#917).** It may be that of somebody who worked there once. R2 allows a blob of `max(2z, z + 6)` cells, so until then it hides a later
  person of up to 48 cells who stays inside, if it is the largest, 24. The area stays.
  - **What renews it:** one slot with a hit of at least half the size. A smaller one lowers the size by up to a tenth, as before, and renews nothing: a leaf must not keep the size of a person.
  - **What the cell has afterwards:** the size it would have if it had never been hit, or the largest of the smaller hits since the last renewal, or its own old size, whichever is least. The first of these is, if a size in the same connected area is not
    too old, the largest of those; else the smallest old one; both at least 3 and at most the default. The smallest, because with the largest a worker's 20 cells would be back as soon as the small cloth that had replaced them rests for 90 blocks:
    **time alone never raises a size.**
  - **The next hit is not averaged with the old size.** It starts from nothing, as the first one did, or from the largest smaller hit if there was one: a leaf must not undo what cloth gave two blocks before. Such a value hides no more than
    the size of a cell that was never hit, until a hit of at least half of it makes it a new size.
    The largest smaller hit, at most 11 cells, is remembered for at most 127 blocks after the last renewal; then it is dropped, and the next hit starts from nothing. Until then small cloth can renew it: 11 cells and up to 125 blocks later 6 give a new size of 10.5,
    so up to 21 cells are hidden for 90 blocks where the 6 alone would hide 12. It can never be more than 22.
  - A **learned** cell keeps its size as before for as long as it is learned: until 90 blocks without an *hour* with motion.

  | added cells, all hit in one slot by somebody of 24 cells | largest person hidden for 90 blocks | afterwards |
  |---|---|---|
  | 16 | 48 cells | 16 (size 8) |
  | 16 or 44, and 4 cells move on one cell of it about every 90 blocks | 48 | 10 (size 4), from block 91 on. If each hit renewed the size: 16 only after about 1,456 blocks (16 months), and with 44 cells still 29 after 546 |
  | 44, and cloth of 4 cells moves there often | 48 | 10 (size 4) |
  | 80 (default 40) | 48 | **48: it does not fall**, since the default hides more |

  **The cost:** cloth that for 30 days of video rests, or moves only with less than half its size, is shown again when it then moves with more than R2 allows for the new size, until a slot has trained it. Measured: cloth of 20 cells in an area of 20, with 1 to 5 slots of 6 cells between its storms. With a storm every 90 blocks or less 0 of 10 were shown, with one every 93, 120 or 180 blocks all 10,
  so about one event a month at most. Without the light motion 0 of 10, since the default of 10 hides it; with 30 light slots between the storms it is shown at every distance, as before, because the size follows them. **Way out of a size that is too large** before the 90 blocks: save the area
  as removed and then add it again, which gives it the default until the next hit, or lock it. With more than 48 cells the default hides more than any measured size: lock it, or add it again as smaller areas that do not touch.
- **A part that is cut off** from an area by a lock, a removal or an edit, and has no hit of its own, has its own default again: half of its cells, at least 3. The hits on the other side no longer lower it.
- **A stored value of version 1** does not say when a size was renewed. That counts as done in the running hour, if a slot of it hit the cell, else in its last hour with motion, else as long ago. So after the update a size that came from single
  slots only is gone at once: in doubt an event is shown. A program from before #917 cannot read version 2 and learns again.
- **New cells** are told only if they or a neighbour can be in `E`: not in the middle of a locked area, but as soon as it is unlocked. What is no longer learned is not new.
- **After a restart** every mark is applied again to what was learned, so the areas are stored before the learned value.
- **Version 2 (#942)** has one more bitmap, 3,668 bytes, and is written only if a cell is not watched; else version 1 is, as before.
- The value has 3,572 bytes with name, version, check sum and revision; damaged, too long or of an unknown version is an error of its own and never "no areas". The switch `filter` is only kept there.

**In the index (#826).** Table `motion_masks`, one row per camera: the learned value and the areas, each with its limit, and a write counter for the areas. The format version is
inside each value, for the learned one in byte 3; the index reads neither. The counter serves compare-and-swap: whoever writes the areas value, the service or a user, names the
count it read and is refused if another write came first. **It is not the revision of section 8.** Its count is inside the value and changes only with a `PUT` or a start-over (section 12), so a newly learned
area or `seen` never makes an open page outdated. A stored value out of its bounds does not keep the index from opening; damage to the file itself does, as for every table.

**A mask belongs to one view (#826).** In doubt an event is shown, so the learned value and the areas are deleted when a camera is removed, and also when the **host, the port, or the
main or sub path** of a camera changes, as an import can do: the id may then stand for another camera or another channel. The camera, its recordings and its events stay. Another
name, login, model or Basic setting keeps the mask. **The cost:** a camera that only got a new address learns again, often for one to four days, and areas drawn by hand must be drawn
again; the import says for which cameras (only `updated` if an earlier run was interrupted after it had dropped the mask). `import`, `camera remove` and `camera add` work beside a running service, so each of these changes also gives the camera a new random
`registration` number, which every read and write of the mask must name: the service with the old view can neither save its mask back nor get the new one. Whether they keep working beside it is an open decision of the owner, to be made before #569 is built (ADR 0013, "Follow-up #569"); until then it holds. The host is only in the
vault, so the import compares it and drops the mask **before** it writes the vault; a crash in between then loses a mask and never keeps a wrong one. It drops it **once more after**
that, for a service that started in between with the old host (#827). It does so also when a vault write fails; if the index refuses the second drop twice, the import
stops and names `camera learn-again`. A host in the vault that cannot be decrypted counts as another one, is replaced, and the import says so. Not covered: a host changed
by hand in the vault (`vault set`, `vault mv`), an import that dies (not: fails) between the vault and the second drop while a service started after the first, an `index.db` that is
restored beside a `vault.db` of another time, and a camera that is turned (residual risk 7). The way out of each is `wardenlens camera learn-again <id>`: it deletes what was learned and
drawn, switches included (they are on again), and renews the `registration`; the camera stays. A running service filters with the old mask until it is restarted, but cannot save it.

**Over a restart (#827).** The judge task of a camera owns its mask. The store works beside it: the judge never waits for a read or a save.

| moment | what happens |
|---|---|
| start | the mask and the areas are read with the `registration` of the listing that started the camera. Until both are known nothing is filtered and nothing is saved, so a mask that could not be read yet is never overwritten. Store busy, or no turn within a minute (below): again after 1 s, doubling to 5 minutes, and one warning. If the read itself breaks off, nothing is filtered or saved until the next start |
| the learned value is damaged or of an unknown version | one line in the log, the camera learns again, the next save replaces the value |
| there are areas that cannot be read | they may be locked, so nothing is filtered for the camera until the next start or a start-over (section 12); learning and saving of what is learned go on, and the areas stay as they are |
| end of a slot with `should_save` | one save. It waits until no event waits to be written, and only one camera saves at a time, so an event waits for one mask at most. After a minute it gives up |
| a save failed | the mask stays in memory, one attempt at the end of each next slot; one warning per hour and camera |
| `CameraNotRegistered` | the camera is gone or shows another view: one line, no more saves. What was learned since the start goes on filtering, because this service still shows the old view; if it happens at the read, nothing is filtered |
| a user changes the areas or the switch (#920) | the new value is written first, beside the saves and without a turn. Then the judge uses it from its next frame on, and what is learned is saved. If the camera has written a newer value of its own meanwhile (a cell became new), it is written again |
| nobody knows whether the areas were written (the commit failed or the call broke off) | nothing is filtered until they are read again, which begins at once; the state is `loading`. The change to this state is doubt in the frame in which it happens: an event that is being judged and hidden is shown at once, one that opens in the next 3 s is shown, and lost video does not keep either hidden. An event whose judging was over stays as it is. A cell that became new since the last write is still new after the read |
| the store has not answered a change 5 s after the request (#920) | the caller gets `not_known_yet`, and the same holds as in the row above, from that moment until the store answers. Then the new areas are used if they are stored, the old ones if they are not, and they are read again if nobody knows. What is learned is not saved meanwhile |
| clean stop | after the last event is stored: one save, if a slot ended since the last one. A save that is on its way ends first, so an older mask never replaces a newer one. No save starts in the last 3 s before the deadline of the stop. While it is not known which areas are stored nothing is saved, and a warning says so if something learned is lost by that |

**The time while the service is off does not count**, whether that is a minute or a year, and the wall clock is not read at all, so a step of it changes nothing. A slot goes on with
analysed time: the running slot is lost and starts again, the hour, the block and the 30 days after which a cell leaves go on where they were at the last save. A stored mask is
therefore as good as on the day it was saved. What moved while nobody looked is not known; if the camera was turned meanwhile, `wardenlens camera learn-again <id>`
or a start-over in the web UI (section 12) deletes the old mask (residual risk 7). A stored mask is used from the first valid frame, but an event needs a complete look-back of 3 s, so nothing is filtered in the first 8 s of video.

## 5. The rules

> Amended by ADR 0019 (#845): only while an event's sources are exactly `{analysis}`, R4 needs `min(2, s)` cells, `s` = the sensitivity; for every other event 2 cells, as below. For events with source `analysis`, R0 has two more cases: a blob outside `E` that only the raising method sees, and a series of light steps that raised or continued the event (ADR 0019 section 4).
>
> Amended by ADR 0022 (#948): for a camera that turns, every picture without proof of the normal view is doubt, R0 (ADR 0022 section 6).

Only kind `motion` is judged. The judge sees the valid frames from 15 frames (3 s) before the **first activity** of the event until 0.4 s after its close and until any second look is over (a frame can be 0.4 s
older than its arrival). It runs at every frame, in this order. `E` is the effective mask; cells outside it are *outside*.

| # | rule | result |
|---|---|---|
| R1 | one track has at least 2 outside cells in at least 3 frames | **real** |
| R2 | in at least 3 frames of a track, a blob that touches `E` has more than `max(2z, z + 6)` cells, `z` = largest usual size of the learned or added cells it covers or touches | **real** (much larger) |
| R0 | **doubt**, see below | **none** for good, only R1 and R2 can still change it |
| R3 | a light step happened: R4 and R5 wait. Second look: until 55 frames (11 s) after the step, without anything of R0 to R2 | **filtered**, `light_change` |
| R4 | a track has at least 2 cells inside `E` in at least 3 frames | **filtered**, `usual_motion` |
| R5 | an ended streak, not earlier than 1 s before the event; 3 frames have passed since | **filtered**, `streak` |

A **streak** is an infrared track of at most 2 frames with at least 3 outside cells in one of them. While an infrared track of at most 2 frames with outside cells has not ended,
R4 and R5 wait.

**Not watched (#942).** The rules see only the cells that are watched. If none of them has a result, an event in which cells that are not watched moved is **filtered**, `not_watched` (section 4); like R4 this counts only until 10 s after the open. R4 goes first: with both, the reason is `usual_motion`, also if the car came first and the event was hidden as `not_watched` before, however late that is.

**R0, doubt**, holds from the look-back until the judge is done, also after the event has closed, so it also turns a `filtered` event into `none`:

- an outside track that is no streak has at least 3 outside cells in one frame;
- outside cells, without streaks, in at least 3 frames of any 25 (5 s);
- outside cells, **streaks included**, in at least 3 frames of any 5 (1 s), or in at least 5 frames of the whole event. This catches a runner in infrared, who is a new streak in
  every frame, and a walker who is seen now and then. It also shows a long event with many insects;
- a wide change, unless a light step follows within 2 frames (a lamp that comes on slowly). This is how somebody close to the camera ends a filtered event;
- in the 55 frames after a light step: any outside cell in any frame, or a plain picture;
- a light step more than 15 s after the first one of a series (each step starts the second look again; a series ends with a second look that is complete);
- a missing or invalid frame in the look-back or later. The look-back must be complete, so an event in the first 3 s after a warm-up is shown. An event whose newest frame is over 2 s old at
  its close is doubt too, also while it is `pending` (section 6 refuses a late `filtered` then as well);
- a mask that covers too much, see below;
- what a rule that is switched off would have filtered, and a start-over (section 12);
- a track whose centre moved at least 4 cells in the last 10 to 15 s, seen in a frame of the event: as far as a track that never trains (section 4). Somebody who walks along inside a
  wide area is shown, also when he began before the event. **The way is forgotten**, because whoever goes through a cloth that never rests is one track with it from then on, for hours.
  10 s are enough for 0.08 cells per frame; the slowest walker of the scenes has 0.2. For tracks that join, the judge unites the ranges of their centres, while the mask computes a common
  centre again: two parts of one wide cloth, 4 cells apart, can train the mask and still be doubt when they join. In the scenes the rule took nothing from learned hedges 4 to 26 cells
  wide, nothing from a cloth up to 6 cells wide and 7 of 174 events from one of 8 or 10 cells;
- an event that started before the frames whose arrival the judge remembers (45 s);
- two tracks that become one after both had outside cells in the same frame (the judge does not keep the cells of old frames, so it cannot add them up).

- **A mask that covers too much.** When `E` has more than **192 cells, a quarter of the picture**, nothing is filtered in that mode, and the state of the camera says so. It is checked at
  every frame, so also for a mask from the storage. The two measured masks cover about 3 %, and the widest hedge of the tests less than 10 %, so a normal view has room. Places that move
  all over the picture taught over 40 %, and a pattern made on purpose all of it. A quarter is also where the UI warns (section 8), so there is one number to explain.
- **An event that waited for a token.** The engine opens at most 10 events at once and then one per 10 s (ADR 0007 section 4, rule 7), so an event can open up to 40 s after its first
  activity, and close in the same step. Judged from the open, whoever caused it would not be looked at. The engine therefore gives both times on the monotonic clock, the look-back
  counts from the start, and the 10 s below count from the open.
- **Stricter than `rules.py`.** The prototype of section 10 has no limit for large masks and no rule for tracks that travel, accepts an incomplete look-back, and does not know waiting
  events. The Rust judge therefore filters the same or less.
- The first verdict comes when a frame has arrived that is at most 0.4 s older than the open. R4 counts only until 10 s after the open, when the engine gives up as well.
- **Built in steps.** #820 builds R0, R1, R2 and R4. Until #828 adds R3 and R5, every light step, the 15 frames after it and every streak are doubt, so these events are shown. The cases
  of ADR 0019 (events that the analysis raised) were added by #847.
- R1 and R2 do not count the 15 frames after a step.
- **Entering and leaving** are R1: a track that enters or leaves has frames outside. The look-back covers what came in before the camera reported.
- **A lamp is often switched on by a person.** Two of the three real events in the data began with a light step. With the warm-up frames of their clips admitted (`--set WARM=0`),
  one is `real` 4 s after the open and the other `none` at once, so both are shown. A lamp and the person who switched it on cannot be told apart in step 1. This is why R3 is so
  strict.
- A slow light change (cloud) is taken up by the median and the background. If it is wide it is doubt; it never trains.

## 6. The verdict on an event

> Amended by ADR 0019 (#845): for events whose only source is the analysis, `filtered` with complete evidence survives lost video, and the crash window is 127 s longer (ADR 0019 section 4).
>
> Amended by ADR 0022 (#948): when a camera starts to turn, its `pending` and `filtered` events that the engine holds become `none`; `marked` ones stay (ADR 0022 section 6).

| code | `verdict` | meaning | shown |
|---|---|---|---|
| 0 | `none` | no judgement: other kind, old row, no analysis, no evidence in time, doubt | yes |
| 1 | `pending` | being judged | yes (section 7) |
| 2 | `real` | a rule said real, or a user did | yes |
| 3 | `filtered` | false alarm, with `filter_reason` 1 `usual_motion`, 2 `streak`, 3 `light_change`, 4 `marked` by an admin, 5 `not_watched` (#942) (append-only) | on request |

**Allowed changes:** `pending` to any; `none` to `real`; `filtered` to `real`, and to `none` (doubt, or the analysis is lost), for a kept closed event too; of the reasons, only `not_watched` to `usual_motion` (#942), because the first says that nothing moved elsewhere. A closed event whose last frame was not fresh keeps its reason all the same: it stays hidden, with the words of what was seen first. `real` is final.
Everything else is ignored and counted. This is what the judge, the timers and a stop may do; section 12 has the rules for `marked`.

**The engine stays the only writer.** Two new inputs; without them its output is what it is today:

- `Analysis { camera, at }` is a lease of 5 s, renewed every second while the frames are valid; `at` is the arrival of the newest one. A `motion` event opens as `pending` while
  the lease runs, else as `none`. When the lease ends, by failure or because the analysis hangs, every `pending` or `filtered` event that the engine holds for the camera, open or
  kept after its close (below), becomes `none`.
- `Judged { id, camera, verdict, at }` changes the event and emits one `Updated` with the whole event. An unchanged verdict emits nothing.

**The two clocks of an input belong to the same instant.** The engine counts from one to the other, so `wall` is the time at which `mono` was read, for a frame that arrived
some time ago too.

**Deadlines** (engine timers on the monotonic clock): `pending` becomes `none` 10 s after the open, or at 30 s if a second look is running (the judge says so by `Judged` with
`pending`). So no event stays pending because something hangs.

**The way of an event to its verdict (#824).** Each analysed camera has one task with its own mask and judge.

| from | queue | to | when it is full |
|---|---|---|---|
| analysis | ring of 10 s | judge | the oldest report goes; the hole in the frame numbers is doubt |
| engine | 64 per camera: opened (with the first activity and the open on the monotonic clock), closed | judge | the notice is dropped and logged. That takes over 3 minutes in which the judge reads nothing and renews no lease, so the events are `none` already |
| judges | 256 for all: leases, verdicts | engine | the judge waits, and drops nothing: a lost `real` would leave an event hidden. It renews no lease meanwhile |

The engine reads the messages of the judges after those of the event sources and never waits for them. A verdict counts with the time at which the engine reads it, so one that
waited does not get past its deadline. The judge reads what the engine tells it before it looks at the next frame. Each judgement is one line in the log with the camera id, the
event, the verdict and the reason; at most 30 lines per camera in half an hour are at `info`, the others at `debug`, and the next one says how many they were. The counts of section 8
are kept beside the open events. They count every closed `motion` event once, by its present verdict, and are logged at a clean stop. A change by a user, mark or undo, moves none of them; marks have a count of their own, which an undo does not lower.

**After the close.** A 2 s motion closes 5 s after it stops (`hold`), a light verdict takes 11 s. The engine therefore keeps **every** closed `motion` event for 30 s after its
close, with its `pending` deadline; at most 14 per camera (the open limit gives 10 + 3 in 30 s, and one was open before). A verdict for a kept event emits `Updated` with the end
unchanged. Any other id is counted and dropped. An event closes as `filtered` only if the newest valid frame is at most 2 s old at the close, else as `none`. The same limit holds
afterwards: if that frame was older, a late `filtered` is refused and counted, and `pending` runs out to `none`. Otherwise what the judge finds in those last 2 s or in a second
look still changes it.

**At `max_open`** a `filtered` event does not latch its sources (ADR 0007 section 4, rule 5), or a person who walks into wind that never stops would raise no event. The sources
that are still active open a **new** event at once: it costs a token as usual (without one it waits, it is not lost), and is judged afresh. What the old event becomes later does
not matter to it. **It starts at the instant of the close on the clock of the input that triggers it** (that input's wall time minus the monotonic time since the close), never
after that input: where the old one ends, unless the wall clock was stepped meanwhile or the old event was opened by a late signal. Then the step heals with this event, and after a step back it may start before the stored
end of the old one. If the wall time of that input is exactly the smallest or the largest one there is (the clamp values of a clock outside 2000 to 2099), it says nothing, and the
new event starts at the stored end of the old one; it would start in 2000 otherwise and be pruned (#824). `none`, `pending` and `real` latch as before (but see section 12 for a rule that is switched off, and for a mark); if such a `pending` event becomes `filtered` in its 30 s, the sources that are still latched are released and
count as active from that verdict on, but not from before the stored end of the old event.

**A doubtful event in wind that never stops still latches.** If somebody walks through such a cloth and the next event opens within about 18 s (15 s and the look-back), it is `none`, or `real` if he is seen
outside. When the camera reports motion without a break until `max_open`, the source is latched, and somebody who comes then has no event until the source reports `Inactive` or is lost.
That can last as long as the wind. It is no worse than without a filter, where every event is `none` and the first `max_open` latches in the same way (ADR 0007, open risk 4). The
recording goes on, and the health report counts the latch.

**Store.** Next free migration: `verdict INTEGER NOT NULL DEFAULT 0` and `filter_reason INTEGER`, with CHECKs (a verdict other than 0 only for kind 1, a reason exactly for code
3), and the partial indexes `events_filtered (camera_id, started_at_ms, id) WHERE verdict = 3` and `events_pending (id) WHERE verdict = 1`. Old rows get 0 and stay visible. The
upsert also writes the verdict while the row is open and never replaces a 2. For a closed row a second statement changes only the two new columns: **from 1 to any code, from 0 to
2, and from 3 to 2 or 0**. The end time and end reason never change.

**Crash and stop.** At start-up `recover_open` also sets open `filtered` rows and all `pending` rows to `none`, at most 250 per statement. The orphan sweep does the same
with a row it closes (#819). `Shutdown` treats the events the engine holds, open or kept, like a lost lease. After a crash the kept ones are found by time: closed `filtered`
rows whose `ended_at` (when the motion stopped; the close comes `hold` later) lies less than 30 s plus the longest `hold` allowed, so 90 s, before the **newest stored time**
(the latest end of any segment or filtered event) become `none` too. Start-up knows only the present `hold`, not that of the run that crashed, and an event that waited for the
open limit closes up to 40 s after its end with any `hold` (corrected by #819). What ended after the start of this run is left out, because the recorders do not wait for the
event store; if nothing is left, every `filtered` row becomes `none`. Unless the clock was set back or forward before the crash, however long before, the newest stored time is never later
than the crash, so none is missed; some that closed up to a segment length earlier are shown again as well. After such a step a finished recovery time (below), or recordings from a clock that was ahead, can keep
one hidden until the clock has passed that time. All these events may have turned real in the part nobody saw.
A `marked` event is not reset: a person has seen it.

**Dying between two of these steps is safe (#819).** The newest stored time is itself stored (table `event_recovery`, one row) before the first reset, as unfinished, and the
last reset marks it finished in its own transaction. A start that finds an unfinished one uses it, so a run that records but dies before its recovery is done does not move the
window past the first crash. A finished one opens no window. It only counts as one more stored time, so that repeated starts without newer recordings do not go back through
older and older events. A damaged row, or an unfinished time later than the start, shows every filtered event. Not covered: a run that records but cannot write even this row.

**Retention, rule 0 of ADR 0007 section 8.** Per camera, closed events filtered **by a rule** (reasons 1 to 3 and 5; for `marked` see section 12) beyond the 20 newest by `(started_at_ms, id)` are deleted: same writer, same 300 s timer, at most
250 rows per statement, before rules 1 to 3. **Overshoot between two runs:** 20 kept, plus what was filtered since: events opened in the last 330 s (a pending one can be 30 s old
at the earlier run), at most 10 + 33 by the open limit, plus one that was open before. So at most **64** such rows per camera. Open events and segments are never
touched. `event_counts` counts filtered rows like others.
**After the clock was set back** (#819), new events start before the ones already kept. The order stays `(started_at_ms, id)`, as the UI sorts, so with 20 kept a newly filtered
event is deleted at the next run until the clock has caught up. Only filtered events are affected.

**R7.** The event is stored and broadcast in the step that opens it, as today. The engine never waits for the analysis.

## 7. What each view does

| view | filtered | pending |
|---|---|---|
| **Recent** | hidden. "Show filtered" lists them with "Filtered" and the reason in words, no colour-only mark | a `motion` card that arrives live waits for the verdict, **at most 1.5 s**, then appears with the small text "checking" |
| **Live grid** | no outline, no reordering, no recap. If the event was active, the tile goes back to its earlier state | the same wait of 1.5 s, then as a normal event |
| **Recap** (server and UI) | not eligible (ADR 0008 section 10) | not eligible until judged |
| **Timeline** | not drawn; the video is there | drawn |

**Why 1.5 s.** R7 allows 2 s and ADR 0007 section 10 gives 0.5 s to the way to the client. In the data (0.4 s of analysis delay included):

| kind | judged with a warm look-back | verdict after the open | in Recent |
|---|---|---|---|
| usual motion | 32 | 30 at once, the latest after 0.6 s | never drawn |
| streak | 4 | median 1.0 s, latest 1.2 s | never drawn |
| light change | 0 filtered in the data; synthetic | 11.4 s | drawn at 1.5 s, leaves at the verdict |
| doubt | 8 | 6 of them within 0.6 s | drawn at the verdict, at the latest after 1.5 s |
| real | 3, none with a full look-back | when R1 or R2 is met | drawn at the verdict, at the latest after 1.5 s |

So only a filtered light change shows up and goes away. The alternative, hiding it for 11 s, would delay the person who switched the lamp on. A verdict that arrives after the
wait acts at once, for an open or a closed event: `filtered` removes the card; `real` and `none` put it back at the place of its start time. A page that loads later shows a
pending event without waiting. A client that ignores the new fields shows every event the socket sends and gets the default list without filtered ones.

**The live grid after a gap (#829).** What changed while the socket was away is learnt from the events listing. Every snapshot counts as the end of a gap, also the first after the
page has loaded, so the listing is read again after it, and once more 5 s later, because the server tells the socket before it writes the store. The listing leaves false alarms out,
but an event can also be missing because it was deleted or is not stored yet. So a closed event that was being judged before the listing was asked for, and that a complete listing
does not have, stays; one more read with `show=filtered` looks for it, and it leaves the tile only if its verdict there is `filtered`. Because the store can be behind, a tile also asks for a
recap 1 s after the live message that made the event eligible (its close, or a later verdict).
A user can also change an event that was `none` or `real`, and an old one. With #913 the list (from before its read), every snapshot and every message of such a change carry `changes`: a random id of the service
run and the number of these changes in it. If a snapshot has another value than the page has, Recent and the grid read their lists anew, as at a load.

**A new learned area is announced.** When learned cells come into `E`, Recent and the Cameras page show "New ignored area on <camera>: check" until an admin has opened the mask page,
where the area can be locked or removed. A viewer sees the text without the link. The notice never delays or blocks the filtering; with `filter` off there is none.

**Seeing and reversing a wrong decision.** "Show filtered" gives the 20 latest per camera with their video, and the marked ones (section 12). "Not a false alarm" on a card makes the event `real`; only an admin's mark can hide it again. To
change future decisions, the card links to the mask, where the area can be removed or locked, or filtering switched off for the camera. For an event with the reason `not_watched` the card says that an area is the cause and that the next such event is hidden too, and links to it. The video is recorded in any case, also
for a deleted event.

## 8. API, roles and accessibility

> Amended by ADR 0022 (#948): four more states of the mask, `turning`, `view_unknown`, `view_not_set` and `elsewhere`, between `off` and `too_large` (ADR 0022 section 6).

| route | role | rule |
|---|---|---|
| `GET /api/v1/events?show=` | viewer, admin | `shown` (default: all but filtered), `filtered`, `all`; anything else is 400. The cursor carries the choice (a new cursor version for `shown` and `filtered`; `all` keeps the old one, #819); a cursor of another choice is 400 |
| `GET /api/v1/events/ws` | viewer, admin | `verdict` and `filter_reason` (or null) in every event, with #913 also `verdict_changes` (section 12; the list has it too). A change is `updated`, also for a closed event: `ended_at` tells. The snapshot holds the open events with their current verdict, filtered ones too, so a `resync` needs nothing new |
| `POST /api/v1/events/{id}/verdict` | admin | body at most 1 KiB, `{"verdict":"real"}` or, with #913, `{"verdict":"filtered"}`, anything else is 400; first in the store, then through the engine to the sockets (section 12). A repeat for an event that is `real` already is not sent to the sockets, unless the engine still holds another verdict. 404 if unknown, 409 `not_motion` for a kind other than `motion`; for `filtered` also 409 `event_open` and `being_judged`. No revision: the last click wins, the same again changes nothing. The answer is the event and `moved` (section 12), once it is stored; 503 below |
| `GET /api/v1/cameras/{id}/motion-mask` | viewer, admin | grid size; learned, added, removed, locked and not watched cells of both modes; `new` per learned area (it has a cell that no admin has seen); mode in use; state (`learning`, `active`, `too_large` when the mask covers over a quarter of the picture and so filters nothing (section 5), `off`, or not analysed with cause; before all of these `loading` and `areas_unreadable`, both with `revision` null and without areas and switches; order below); counts since start of real, none and filtered by reason, and `since`, when that was, in UTC Unix milliseconds; with #913 `marked`; `revision`, a text of the `registration` and the count of edits; `view`, a text of the `registration` alone (#833): a page that edits areas sees by it that the camera shows another view than when the editing began, and offers only to load the areas of now, because those that were drawn do not fit; null where `revision` is; `read_in_block`, the block of analysed time of this answer; with #915 `rules`, one switch per reason; `progress` or null (section 12) |
| `PUT /api/v1/cameras/{id}/motion-mask` | admin | replaces the user areas and the switch `filter` (`true` or `false`); the body has `revision` and `read_in_block` as they were read, and the lists `added`, `removed`, `locked` and `not_watched` of cells as `[column, row]`; every field is required, an unknown one is 400; body at most 16 KiB; a cell outside the grid, listed twice or with two marks is 400, and so are fewer than 77 watched cells; an old revision is 409 `outdated`; 409 `loading`, `areas_unreadable` and `other_view` as below. Works on the next frame, without a restart. With `filter` off no event is filtered; learning goes on. With #915 also `rules`: all three switches, or left out and then unchanged; an unknown or missing name in it is 400 |
| `POST /api/v1/cameras/{id}/motion-mask/reset` | admin | body at most 1 KiB, `{"keep_areas":true,"revision":"..."}`, both required, else 400; an old revision is 409 `outdated`. With `loading` or `areas_unreadable` only `keep_areas` false and `revision` null are accepted, else 409 with that name. 409 `other_view`: the camera was removed, changed or told to `learn-again` since the service started, which must be restarted. If only a start-over of this service came in between, a write is `outdated` instead, and a `GET` reads again. The answer is that of the `GET` |
| `POST /api/v1/cameras/{id}/motion-mask/seen` | admin | sent by the mask page with the new cells it has drawn (at most 16 KiB); only these stop being new |

- **One state is told where several hold,** the first of: `loading`, `areas_unreadable`, not analysed, `off`, `too_large`, `learning`, `active`. So `active` means that usual motion is filtered now, and
  `learning` that the mask is empty and every cell is watched: nothing is learned or added, or all of it is removed or locked. In `too_large` the cells that are not watched hide nothing either (section 5), and the page says so. `filter` is told beside the state, so a page also knows of a switch that is off while nothing is analysed.
- **Two kinds of 503** for the writes. `unavailable`: refused or failed for certain, nothing has changed. `not_known_yet`: the write has begun and has no result after 5 s; the change may still come, and the page says so and reads again.
  A write that has not begun by then is dropped and is `unavailable`. For a verdict (#841) a failed commit is `not_known_yet` too, and the engine is told all the same; over 16 verdicts of users at once the next is `unavailable`.
  A mask write and a start-over wait for the index (2.5 s), not for the turn of a save (section 4): they are one short transaction that somebody waits for.
- Writes follow ADR 0009 (CSRF, `Origin`). A mask write is logged with user id, camera id and the numbers of cells, since a large added area can blind a camera.
  A changed switch is logged with its name and new value, a start-over with whether the areas were kept, a mark and its undo with event id and camera id, each with the user id or the id of the API key, also when the client has left or was told `not_known_yet`. This is the service log, not the
  `auth_log` of ADR 0020, whose bound is computed for changes of access.
- An API key (ADR 0020 section 6) needs `events` to read the mask and `manage_cameras` for every write here, for the camera in the path or that of the event; an event of another camera is 404.
  A key without `events` gets 204 without a body for a write that succeeded.
- The UI warns when `E` covers more than 25 % of the picture, because nothing is filtered then (section 5). In the data it covered about 3 %.
- The mask is drawn over the live player that exists; the server makes no picture. Kinds of cells differ by pattern as well as colour, with a legend and a text summary. Every
  edit works by keyboard, and the switches have a name and a state for screen readers.

## 9. Configuration, state and failure

> Amended by ADR 0019 (#845): settings per camera for raising events (ADR 0019 section 6).

`[analysis] enabled` (default `true`). `false` means no sub session, no child, and `none` for every event. All other values are constants of this ADR: they describe pictures, not
a site (ARCH-7). Staging sets `false`, because every analysed camera holds one more live connection to production (ADR 0013 section 3).

| failure | effect |
|---|---|
| decoder missing, sandbox refused, crash, hang, flood, bad bytes | the lease ends, open events become `none`; restart with delay; recording, live view and events go on |
| sub session down, gap, warm-up | the same for that camera |
| store busy | the mask stays in memory and is saved later (section 4, over a restart); the verdict uses the event write queue |
| analysis slower than the video | the subscription ends as `lagged`, then as for a crash |
| the store refuses a mark or its undo | nothing has changed, on no page: the store comes first (section 12) |
| the cells of an event are lost (queue full, store refuses, judge ended) | no record of them (section 12); event and verdict do not wait for them |
| a start-over fails for certain | the old mask stays in use and due for saving, and the page says so. If its job breaks off without a result, nothing is filtered or saved for the camera until the next start |
| stored switches with an unknown bit or version | `areas_unreadable`: nothing is filtered (section 4) |

Causes in the state: `disabled`, `no_sub_stream`, `codec_unsupported`, `source_down`, `decoder_missing`, `sandbox_unavailable`, `decoder_failed`, `warming_up`. The log names
camera id and cause once per change, never an address; a new reason for the same cause is a line too. The same line comes at most every 15 minutes for one camera, and
`warming_up` only when it lasts over a minute (#822).

## 10. Evaluation

**Protocol, fixed here before the product code is tuned.** Input: labelled events and the recorded video, with at least 10 s before each event.

1. Learn from all video of a camera except the half of the evening that is judged (halves in time order), then swap. The learning video must be continuous and cover the days
   before, since section 4 needs 6 hours over at least 17. No event is judged with a mask that saw its slot.
2. **Filtered** means the verdict at the end of judging is `filtered`, whatever the reason. `pending`, `none`, missing video and decode errors count as **not filtered**.
3. Goal: at least 85 % of the events labelled wind or streak are filtered **and** no event labelled real is. Light changes are reported apart, because a lamp and the person who
   switched it on cannot be told apart in step 1. Events without usable video are reported apart. **Before the result was known, the goal covered all false alarms**; both
   readings are given.
4. Report by label and reason, as counts. A constant changed after looking at the result needs new video for the next claim.

The replay command is `wardenlens analysis replay` in `cli`: it uses the product's own crates and opens its input read-only.
With `--areas` it learns and judges with areas from a file (#942), as if they had been drawn before, and counts the events that such an area hides.
What is learned from continuous video, and what keeps places from being learned, is measured without labels by `wardenlens analysis measure` (#866).

**How `replay` keeps the protocol (#825).**

- One pass over all files of a camera teaches a mask for each half of its labelled events, in the order of time. The time of that half, from 10 s before its first event to the
  last look at its last one and 5 minutes more on each side, is not shown to it.
- Each mask carries the times it saw. It judges only events that lie more than 5 minutes from all of them, also when it comes from a file of an earlier run (`--save-masks`,
  `--masks`). An event that every mask saw is unjudged, `mask_saw_the_event`. A frame that is not shown is a missing one for the mask, so a slot that was running then starts again.
- An event is played from 30 s before it, and judged by the judge of the service with the learned value as the index stores it. That function knows no labels: whoever calls it without `replay`
  must know himself what the mask saw.
- **Unjudged** with the cause, and never filtered: a wrong entry (it keeps its label, so a real event stays in the sums), one without an end (`no_end`: what comes late in an event can
  be what makes it real), entries that disagree about one event (`contradiction`), a stretch of more than 1 s of the needed video that two files show (`overlap`: the clock went back, and nobody knows
  which file the event was in), a camera without files or mask, video that is missing or cannot be decoded between 10 s before the start and the last look (0.4 s
  after the close), a judge that missed frames in between and had found nothing real before (`missing_frames`), and a run that was stopped.
- Each event is told with the number of cells of the mask that judged it, and events judged with an empty mask are counted apart: that such a mask filtered no real event proves nothing.
  A mask of a stopped run is marked in the file and in the report.
- For `overlap` the longest single stretch counts, not the sum over a long event: at every border the next file can begin a little early. A file that cannot be read, or the lost rest of
  one that is cut off, counts as showing all the time up to the start of the next file, at most 600 s.
- **Not seen:** a clock that was set while a file was recorded. The time of a picture is the start of its file and what was recorded since, but the event has the time of the new clock. So
  until the next file begins, the video of another moment is judged, unless two files happen to show the time of the event.
  Nor is it seen when a lost file ran past the start of the next one in the list, because the clock went back while or before it was recorded: only its time up to that start counts.
- An event of more than 1 h, the longest of the service, has a wrong time (`bad_time`).
- The label file gives when the motion stopped; the close is taken to come 5 s later (the usual `hold`), and the open at the start.

**Result of the prototype.** 63 events of one evening: 3 real, 60 not real. The 60 are 52 wind or streak (among them 1 with nothing visible and 2 without usable frames) and 8
light.

| mask | not real: filtered | wind or streak | light | real |
|---|---|---|---|---|
| **places taken as learned**: the other half of the evening, all rules, but one hour with motion is enough | **47 of 60** | **47 of 52** | 0 of 8 | **0 of 3** |
| all rules with 6 hours, from the other half and 22 to 40 s of every few hours of the week before | 7 of 60 | 7 of 52 | 0 of 8 | 0 of 3 |

The first row says what the filter does once the cloth is learned. The second cannot be better: 75 short samples of a week do not contain the hours the rule asks for, and no
continuous video exists. Without the 2 events that have no frames, whichever side they are on, the first row gives two readings:

- **wind and streak** (the goal above): 45 to 47 of 50, 90 to 94 %, 43 needed: **met**;
- **all false alarms** (the goal as first set): 45 to 47 of 58, 78 to 81 %, 50 needed: **missed**.

By rule: 42 R4, 5 R5, 0 R3. The 13 that stay visible: 8 light changes (4 moved after the step, 1 other doubt, 3 R1) and 5 others (4 doubt, 1 R1).

**What this does not show.** The constants were chosen on the same evening. Three real events are few, and their clips have less than 3 s of valid frames before the event. R2
decided no event. Four things differ from the rules because the stored grids cannot give them: hours and blocks are clock hours, because samples have no analysed time; the
background was not seeded again after a light step, so cells active in the 5 frames before are left out; a clip covers one minute of its slot, so 2 windows of 10 s are asked for
instead of 4; the mode and the plain picture are unknown, so every clip counts as infrared and as not plain.

**Sensitivity** (each constant changed alone, first row of the table; no real event was ever filtered):

| changed constant | filtered of 60 | reading |
|---|---|---|
| unchanged | 47 | |
| no growing; grow by two | 24; 47 | growing by one cell is needed |
| cell active from 15 or 30 pixels | 47; 40 | |
| 1 or 3 windows of 10 s in the stored minute | 47; 28 | **sensitive**; the product's 4 in 5 minutes could not be tested on these clips |
| 2, 4 or 5 slots per hour with motion | 47; 40; 16 | the clips cover at most 8 of 12 slots, a half less, so this is stricter here than in the product |
| size change of a passing track 2 or 4; with movement 1.5 or 2, or from 1.5 cells | 43; 47; 44; 47; 43 | smaller values take flapping cloth for a person |
| no chains; chains over 5 or 10 s, or 2 or 5 cells; from tracks of 1 or 3 frames | 47 each | these clips last one minute. On synthetic slots of 5 minutes, chains from single frames cut the slots that train a cloth among insects from 12 to 5 of 12, and chains over 5 s or 5 cells stop a hedge from being learned |
| no training at the picture edge | 19 | rejected |
| R1 from 2 or 5 frames; wait of 10 frames after a streak | 43; 48; 46 | |
| streaks in 3 frames of any 10 or 25, or not counted within 1 s; doubt from 3, 4 or any number of frames of the event | 45; 45; 48; 45; 47; 47 | |
| largest blob 12 or 40 cells; travel 3 or 6 cells; doubt from 2 or 5 cells, over 3 s, 10 s or the whole event; look-back 1 or 5 s; wide from 60 or 200; R2 with 3 or 12 more cells; streak from 2 or 5 cells; second look until 8 s | 47 each | no influence in this data |

## 11. Hook for step 2

`trait Recogniser { fn recognise(&self, frame: &Frame) -> impl Future<Output = Result<Vec<Seen>, RecogniseError>> + Send; }` in core, called by the judge task for a `pending` or
`filtered` event. A recognised person, vehicle or animal gives `real`. No answer, a late one or an error changes nothing. All else is ADR 0018.

## 12. Corrections by an admin (#911)

| control | why a person is still shown |
|---|---|
| mark an event | it hides one ended event that a person has looked at, and changes no mask and no rule |
| add the offered cells | an ordinary added area (section 4) that the admin saves himself; R0 to R2 hold in it |
| switch a rule off | only adds doubt, and does not silence the source either (below). On again is the state of section 5 |
| start over | R0 and R1 hold. Without areas nothing is left in `E`. **In a kept added area sizes are judged as on its first day until one of its cells is hit again in this mode:** in one of 8x12 cells where 4 were usual, R2 begins above 96 cells instead of 10. A person who stays wholly inside can be filtered there meanwhile; so can one in a mask that was `too_large` and no longer is. The question says so |

### Marking a false alarm (#913)

| what to do with an event that is still open | verdict |
|---|---|
| hide it until something new is seen | no: motion that goes on brings it back within a second, and without an analysis nobody watches |
| hide it whatever comes | no: somebody who walks in would be in a hidden event |
| close it and open a new one | no: the new card appears at once |
| **refuse until it has ended** (409 `event_open`) | **chosen**. The card says "can be marked when it has ended", at most `max_open` later. 409 `being_judged` until the judge is done with it, or the engine no longer holds it (30 s after the close at most) |

- **Result:** `filtered` with reason 4, from `none`, `real` or a rule's `filtered`. The card says "Filtered: marked as a false alarm by a person", without a name.
- **Evidence wins over a mark made before it.** The judge says when it is done with an event, after its last verdict and on the same queue, so normally no `real` crosses a mark. If one does, and the engine's
  verdict is no longer the one for which it allowed the mark, `real` stays: with the new count, stored and sent. Doubt, a lost lease, a stop and a crash undo no mark.
- **A mark releases the sources that the event silenced** at `max_open` and still silences, also after the 30 s: the engine notes for each latched source which event latched it. They open a new event at once, as after a late `filtered`.
- **Undo**, right after the click or later, is `{"verdict":"real"}`. An event that was `none` is `real` afterwards.
- **Which copy is newer.** Marks and undos can alternate, so the order of verdicts no longer tells. A new column `verdict_changes` counts the
  changes by a user and is sent with every event. **The copy with the higher count wins; with the same count the rules of section 6 hold, and `marked` can only become `real`.** This holds in every statement.
- **The store comes first**, for a mark and an undo, **one change of an event at a time:** the statement, when no write of that event or its cells is queued or under way; then the engine, if it still holds the event or
  its latch (it ignores a lower count); then every socket. So no page holds a change that a crash took back. Once the statement has succeeded the rest follows, also if the client has gone or was told `not_known_yet`; the same mark again repeats it.
- **How long it is kept:** as long as a shown event, under rules 1 to 3 of ADR 0007 section 8. It neither counts among the 20 nor is deleted by rule 0. In the same 20 it would be gone
  within hours on a windy day. Rule 0 and the crash recovery get a partial index of the events filtered by a rule, and the list of filtered events over all cameras one in the order of the start: it can now have thousands of rows.
- **The video is not touched.** It stays in the timeline, and the storage rules (ADR 0005) do not look at marks.

### Which cells moved (#913)

| option | verdict |
|---|---|
| in memory only | no: every restart loses last night |
| **a column `moved` in `events`, 96 bytes (one bit per cell), null if not known** | **chosen**: at most 2 MB per camera at 20,000 rows, 100 MB at the backstop of 1,000,000; deleted with its event |
| a table with its own limit | no: one more retention rule |

- The judge keeps the cells of the frames whose arrival it remembers (45 s, 22 KB per camera) and unites, per event, the cells of all blobs in its frames (section 5, look-back included); settling frames
  and wide changes have none. When its judging is over, whatever the verdict, the event writer stores them after the event. Both modes give one set, because user areas have no mode.
- The answer to the mark carries them. The UI then **offers** "Add this area to the mask": the editor opens with these cells selected and nothing saved. Locked cells are
  not selected. Without cells it opens without a selection.

| stored in `moved` | answer | text |
|---|---|---|
| 96 bytes | the cells | the offer; with no cell in it, "Nothing moved that an area could cover" and no offer |
| 0 bytes: a frame was missing or in a warm-up, or the judge refused the event | `incomplete` | "The video of this event was not fully analysed, so it is not known where something moved." |
| null, or a damaged value | `no_record` | "There is no record of where something moved. The event may be older than this function, or the analysis was not running or did not finish." |

### A switch per rule (#915)

- Stored in the areas value next to `filter`, as one bit per rule that is **off**, in a new version of that value. The version before it, and a camera without a value, mean all on.
- **What a rule that is off would have filtered is doubt (R0):** usual motion as R4 counts it, a streak, a light step. So the event is `none` even if another rule would filter it as well, and R1 and R2 still
  make it `real`. Dropping only the rule would let an insect hide the moving cloth that the admin wants to see.
- **It does not silence the source.** A `none` event latches at `max_open` and a filtered one does not, so in endless wind the switch would cost the event of somebody who comes later. If the switch is the only
  doubt (it is checked last), the judge says so with the `none`, and takes it back when another doubt comes. For the latch, and only there, the engine treats such an event as `filtered`, with the same
  conditions (lease, fresh frame, 30 s). The price: a new shown event every `max_open` while the wind lasts, 6 an hour, instead of one.
- `filter` off means all three off, whatever they say, and silences no source either; they keep their values, and the page shows them as without effect now.
- Off works from the next frame on, also for an event being judged: if it was hidden by that rule, it is shown. An event that has seen a rule off stays in doubt when the rule is switched on again.
  Verdicts of events whose judging is over do not change. Learning always goes on.
- While usual motion or `filter` is off, there is no notice of a new area. The cells stay new, and the notice comes with the switch.

### Starting over (#916)

| | keep my own areas | delete them too |
|---|---|---|
| learned cells, hours, usual sizes, the running slot and the count of analysed time, both modes | deleted | deleted |
| marks "new" | deleted | deleted |
| added, locked | kept. The measured sizes are gone, so added cells have the usual size of an area that was never hit | deleted |
| removed | kept; the 42 blocks begin again | deleted |
| `filter` and the rules | kept | kept: they are choices, not places. Only if the transaction cannot read the value they are on again, and the question says so |
| recordings, events, verdicts of events whose judging is over, other cameras | kept | kept |

- **One transaction** sets the learned value to null, writes the areas value and gives the camera a **new `registration`**, as `learn-again` does. Every save names the number it knows, so none that comes late can bring
  the old mask back: not one that is already on its way, not that of a judge that has ended or panicked, not the last one at a stop. A crash leaves the old or the new state.
- **Who holds the old number.** The running judge takes over the new one with the empty mask when the transaction has succeeded; until then it uses the old mask. An answer to a read or save that named the old number then
  means nothing to it, also while the start-over is under way. An ended judge is refused at its last save. Another service is in the state after `learn-again`: it filters with its old mask until it is
  restarted, saves nothing, and its mask routes answer `other_view`. The service keeps the current number of each camera in one place, so the route works the same without a judge.
- If the client has gone, a start-over that has begun still finishes. No open page can hold the revision that follows, because the number is part of it.
- **Events.** The change is doubt in the frame in which it happens: an event being judged, and one that opens in the next 3 s, is shown.
- With areas that cannot be read, also for a damaged write counter, the row is deleted and made anew. `camera learn-again` remains for a camera whose service does not run.
- **Afterwards** the state is `learning`, or `active` where added areas are kept, with the progress at its start in both cases. Streaks and light changes need no mask and are still filtered, unless
  switched off; the question says that too.

### What the page can say about the learning (#912)

The mask holds these numbers; `progress` gives them, or null: "It is not known how far the learning is", if no judge runs or the state is `loading`.

| number | sentence |
|---|---|
| analysed time since the learning began (blocks, hours, slots; one count for both modes) | "31 hours of video watched." Below 24: "A place can be learned after 24 hours of video at the earliest" |
| per mode: learned cells | "By day: 12 squares learned.", or "nothing learned yet" |
| per mode: cells not learned, removed or locked, with an hour with motion in the last 42 blocks | "8 more squares have moved.", or "Nothing else has moved often enough to count." |
| the most hours of one of these, 1 to 5 | "The furthest has 4 of the 6 hours it needs." |
| the same, 6 or more | "The furthest has enough hours. It is learned with another hour of motion, if its first one is then about a day of video back." The rule compares the first hour with the **running** block, so it is not learned by waiting |

**Not to be said:** a percentage, a date or remaining time, "finished", or that a place *will* be learned. All of that depends on what will move; hours can expire, and learning never ends. The times are hours of
analysed video, not of the clock. `active` only means that `E` is not empty.

### Versions and rollback

| change | version | the older program |
|---|---|---|
| #913: reason 4, `verdict_changes` (CHECK at least 0), `moved` (CHECK null, 0 or 96 bytes; a damaged one never fails a list), two partial indexes | next free index version at merge (ADR 0021 has a step waiting too) | refuses the index; the rollback restores the snapshot (ADR 0013). Marks made since are lost, **and so are locks and start-overs: an old mask filters again.** `docs/deploy.md` tells the admin to check the masks after it. A page that was loaded before the update does not know reason 4 and shows a marked event until it is loaded again |
| #942: reason 5 | index version 11, without a change of a table | refuses the index, so it loses no area and no event without a word; `docs/deploy.md` has the way back. A page that was loaded before the update shows events with reason 5 |
| #942: cells that are not watched | version 2 of the areas value, only where there are any | cannot read it: filters nothing for that camera and shows every event |
| #915: the switches | next version of the areas value, no index step | cannot read any areas value that was written since: filters nothing for that camera and shows every event |
| #917: when a size was renewed | version 2 of the learned value, no index step | cannot read a learned value that was written since: logs it, learns again and replaces it. Areas stay |
| #916 | none | reads null as "nothing learned" |

## Consequences

- Easier: Recent shows what matters without a click; the sub stream is decoded once for everything that comes later.
- Harder: we build and update ffmpeg ourselves. Whoever maintains the image follows ffmpeg's security page and changes the version and sha256 in `docker/Dockerfile` and in the
  fixture that `docker.test.sh` compares it with, and rebuilds after a glibc advisory, since the program contains the C library (steps: `docs/deploy.md`).
- Cost for five cameras: about 17 % of one core, about 150 MiB in the children, one more permanent camera connection each. The sub hubs of ADR 0008 now always exist.

## Residual risks

1. **A second session held for days** is not measured on any camera. If a camera drops it, that camera is not analysed. If it disturbs recording, the rests of section 1 make that rare, and
   `analysis.enabled = false` ends it; the wiring task checks this on the live system.
2. **Accepted by ruling 3:** a person who is inside a learned area, stays there and moves like the usual motion is filtered. So is one who is wholly inside the grown mask for the
   whole event, is not larger than R2 allows and moves less than 4 cells. In an added area R2 allows as many cells as were added until something was hit there in this mode, then `max(2z, z + 6)` cells for a measured size of `z` (section 4). **Somebody who worked in an added area for one slot leaves his size there, at most 24 cells, so a later person of up to 48
   cells who stays inside is filtered:** until something smaller has moved there often, or until 90 blocks (30 days of video) without a hit of at least half that size. Smaller hits, say of a leaf, do not prolong this; a hit of at least half of what the size is by then does: 12 cells at first, fewer after each smaller hit (three hits of 11 lower it from 24 to 21.5, and the third renews it). After that `z` is at most the default (half the cells of the area, at least 3), so an area of 4 cells
   still hides up to 9 cells and one of 16 up to 16. A smaller hit of those blocks, at most 11 cells, can be renewed until 127 blocks after the last hit that renewed the old size, and then hides up to 22 cells for 90 blocks more. An area of more than 48 cells keeps such a size, because its default allows more.
   The way out is to save the area as removed and add it again (above 48 cells: as smaller areas that do not touch), or to lock it. A part cut off from an area without a hit of its own has the default again. Locking the area prevents all of this. **Somebody whose brightness is within 10 levels of the ground behind him is not
   seen at all**, whatever his size, so beside usual motion his event is filtered. This matters most at night; section 3 has the threshold.
3. **A place where people move without passing can be learned**: somebody working on one spot, or **a stretch between two hidden places on which the centre moves less than 4
   cells**. That can be a gap, a row of such gaps if a post hides 5 cells or more, or hides somebody for over 3 s, and all persons are alike, or a row of slits of 1 cell with 3 hidden (there also different persons), or a full diagonal behind posts that show 3 cells and hide 4 (equal persons), or a way straight towards or away from the camera: far off (persons of 3 to 8 cells), but also at 5 to 10 m, with
   persons of up to about 20 cells. It takes 4 windows in each of 3 slots of 6 hours within 14 days, over at least 17 hours. For the way at 5 to 9 m that was at least 3 passes
   per slot, so 54 passes. Measured with 4 slots per hour, of 24 later persons 0 to 6 were filtered at 3 per slot, 14 to 22 at 4, none at 2. Then the same movement there is filtered until 30 days without it.
   Somebody faint who is seen for 1 s and lost
   for over 3 s, again and again, teaches his path at 0.2 cells per frame and 8 times per slot; not at 4 times or at 0.3 cells. Whoever is seen outside it is still real. **No cheap rule was found:** passing from 2.5 or 3 cells of movement (47 of 60, as now) filtered as many persons; from 2 cells, only 21 of
   60 false alarms are filtered; with a size change of 1.7 and 1 cell of movement, 43. The notice of section 7 tells the user, and locking the area prevents it.
4. The camera's clock text changes all the time. It is learned like a plant. If it covers 2 active cells or more, it can be the evidence of R4 for an event in which nothing else
   is visible.
5. A real thing in infrared that is visible in **at most 2 frames within a second and 4 in the whole event** is filtered as a streak, or does not disturb a filtered event,
   whatever its size. By day the same holds for 1 or 2 cells beside usual motion. Something large that rushes past close to the lens (over about 60 % of the picture width per
   frame) can look like a light change, by day too.
6. **The lamp shows a person who then stands still** for the whole second look: he is part of the new background, and the event is filtered as a light change. When he moves, the
   camera reports again. A lens covered by something with a pattern is not a plain picture and can be filtered the same way.
7. After a camera is turned, the old mask stays for 30 days, over restarts too. A start-over in the web UI removes it at once and can keep the areas drawn by hand; `wardenlens camera learn-again <id>` and a restart remove it all. **Amended by ADR 0022 (#948):** this is now about a camera that is turned by hand; for one that turns itself see ADR 0022 section 6 and its risk 4. **Nothing in the mask limits the share of the picture that is learned:** small places all
   over it that move in the same gusts (shadows of leaves, a camera that shakes) taught over 40 % of it. The judge therefore filters nothing above a quarter (section 5).
8. A new native decoder reads camera data. Section 2 limits what a hole in it is worth: false pictures, so wrong verdicts for that camera, at most one core (shared by the
   decoders), and 512 MiB per decoder and 256 threads for all that start together. Decoders
   that are taken over one after another hold up to 256 more each, because each start counts the tasks that exist: about six of them can use up the `pids_limit` of 2048, and
   then the service cannot start threads and recording can suffer.
9. If the service is killed (`SIGKILL`), its decoders are not. Linux can tie a child only to the **thread** that started it, and such a thread of the service may end while the
   service runs. ffmpeg ends at the end of its input. A decoder that was taken over can stay, inside its sandbox, until the container stops.
10. **An admin, or whoever holds his login or key, can hide real events with marks**, by a script also every one as it ends. They stay under "Show filtered" with their video as long as shown events, the
   filter page counts them, and the log says who did it. There is no limit per user: an admin is trusted.
11. **The offered cells can contain the way of a person** who was in the marked event too. Added, they filter only small motion that stays inside them (risk 2); entering, leaving and crossing are still shown.
12. `learn-again`, and an import that changes the view, switch a filter or rule that was off on again: the id may stand for another camera, and the index cannot read the switches. Both must say so.
13. **A person is not reported on cells that are not watched** (#942). That is their purpose, and nobody is told apart from a car there. A person beside them who is so faint that not 2 cells in 3 frames nor one of the doubts of R0 come together is hidden if something passes there during the event, where without the area the
   event would have been shown because of the car. Somebody who comes from there into a learned or added area is shown, also if no frame shows him in both at once. At 5 frames per second he would have to jump over a whole free row. The same holds if nobody saw him move within one cell of the border in the 10 to 15 s before, for example behind a wall along the whole border, or if he came more than 10 to 15 s before the event: then he is judged by what he does in the area, as a person is who has been there for long. A vehicle so near that over half of the picture moves is shown.

## Owner actions

Approvals needed before the decoder tasks start. Sizes and versions as of 2026-12-25 (crates.io, ffmpeg.org).

| # | what | licence | size | without it |
|---|---|---|---|---|
| 1 | program **ffmpeg 8.1.4**, own minimal build in the image; build stage only: `make`, `nasm`, `xz-utils` from Debian | LGPL-2.1-or-later; the image carries the licence text and the source address | 4.6 MiB in the image, 11.2 MiB source download | no filtering at all |
| 2 | crate **landlock 0.4.8**, with `enumflags2` and `enumflags2_derive` 0.7.12, used by `decode` | MIT or Apache-2.0 | 72 KiB, 17 KiB (source) | the decoder could read the vault key, or a second container is needed |
| 3 | crate **seccompiler 0.5.0**, used by `decode` | Apache-2.0 or BSD-3-Clause | 127 KiB (source) | a taken-over decoder could send UDP into the network and, through the limits of the service process, stop the recording |
| 4 | new direct uses of crates already in the tree: `decode` uses `tokio` (`process`, `io-util`, `time`, `sync`), `rustix` (`process`, `thread`), `thiserror` and `core`; `cli` uses `decode` | as today | none | 1 cannot be connected |

GPU access: nothing now. Step 2 will need the reservation that `compose.yaml` already has; ADR 0018 asks for the rest.

## Downstream tasks

Epic #812, with the sections each implements. **core**: cell activity 3; verdict through the engine 6; learned mask, user areas 4; judge against the mask 5 (R0, R1, R2, R4); streaks and light
changes 5 (R3, R5). **decode**: supervised child 2. **docker**: decoder in the image 2, Owner action 1. **index**: verdict and the 20 latest 6; mask storage 4. **api**: list and
socket, mask routes 8. **cli**: analysis of the sub stream 1, 9; learn and judge 5, 6; keep the mask 4. **ui**: Recent 7; live grid, recaps, timeline 7; show and edit the
mask 8. **corrections**: table below. **tooling**: replay, measure the labelled evening 10. ADR 0018 and the recognition tasks 11.

| ticket | from section 12 |
|---|---|
| #830 | no new field. A removal dated after the present block counts as made now, since a damaged mask starts its blocks again. A later version must be easy to add |
| #831 | `progress`, with its accessor in core; the states `loading` and `areas_unreadable`, the revision with the `registration`, both 503. With `filter` off a `none` event does not silence its source (section 12, the switch per rule). The import and `learn-again` say that switches are on again. Tests: `PUT` on unreadable areas changes nothing; an open page is refused after `learn-again` and after the camera was removed and added |
| #920 | the running service behind these routes: the stored areas are read at the start and used, a change is stored first and then used by the judge, every state and error comes from the store, and the change is logged where its outcome is known. The judge task makes the writes of the areas value one at a time. `filter` is one switch, in the areas; one place decides that nothing is known yet. Tests: from the write to the verdict; a restart with `filter` off never filters; a client that leaves does not stop its change |
| #832, #914 | no notice while usual motion or `filter` is off; #832 says that the mask is not used then |
| #833 | the editor can open with a selection that is not saved, and without one |
| #841 | nothing of the mark; the answer waits for the store, with both 503 of section 8. #913 adds the count to its route; there the store comes before the sockets already |
| #912 | the sentences of "What the page can say", and no others about progress; a text for each state and each 503. Test: 6 hours in block 0, a quiet block 3, then one more hour |
| #913 | reason 4, count, cells, index step, UI order by count, `changes`. The button is for events that have ended; an open live tile cannot be marked. `may_become` itself refuses `marked` to `none`, or the lease timer never ends. Tests: a mark after 30 s in lasting wind opens a new event; a crash between click and store leaves no page with a hidden event; a mark during a socket gap, and between the list and the first snapshot; a mark before the judge is done is refused; mark and undo at once; a list with 20,000 marks |
| #915 | the switches as doubt that does not latch (a lost lease takes that back, so its timer runs for these events too), new version of the areas value; after #828. Test: endless wind with usual motion off, then somebody comes after `max_open` and has an event; a lease lost and back before `max_open` |
| #916 | the route and the question. Tests: the old mask stays away after a judge that ended or panicked, with a save on its way, and with a start-over during a stop; no result after 5 s is `not_known_yet`. "Learning" in its criteria reads as "progress at its start" where added areas are kept |

## Appendix A: measurements

Host: 4 cores, load average about 7 from other work, Linux 7.0, 2026-12-25; every run on one core (`taskset -c 1 nice -n 15`). CPU is user plus system time of the child from `wait4`. Synthetic
video only: `testsrc2` with noise, H.264 High, one fragment per frame, 30 s in the five sub-stream sizes of ADR 0003, 10 s in three main sizes. Real video can cost more. Peak memory of a
live run includes the moment before `exec`, so it is an upper bound; from a file the static build peaked at 13 MiB. Scripts: `spikes/video-analysis/`.

```bash
cd spikes/video-analysis && W=<scratch directory>
rustc -O grid.rs -o $W/grid && gcc -static -O -pthread probe.c -o $W/probe # sandbox.rs, openh264.rs: scratch crates, see their first lines
python3 -I bench.py /usr/bin/ffmpeg $W clips cpu main live cuvid grid # sections 1 to 3; again with the static build and with the sandbox
sleep 60 & sandbox $W/probe <file> $! | cat                           # section 2, what the child can reach (stdout must be a pipe)
./scenes.sh $W                                                        # section 3: quiet, lamp, lamp then person, crossing, cloth
python3 -I learn_check.py $W/grid                                     # sections 4 and 5: traffic, doubt, light; exit 1 on a failure
python3 -I store.py                                                   # section 6: CHECKs, query plans, the cap of 20
python3 -I rules.py <data directory> [--set NAME=VALUE]               # section 10, second row; data of real cameras, never in the repository
python3 -I rules.py <data directory> --plan half --set HOURS=1 --set APART=0   # sections 7 and 10, first row and sensitivity
```

The minimal build, in the unpacked source (here with nasm; linked with `LDEXEFLAGS=-static`; 3 min 8 s of CPU):

```bash
./configure --disable-everything --disable-autodetect --disable-network --disable-doc --disable-ffplay --disable-ffprobe --disable-avdevice \
  --disable-swresample --disable-debug --enable-decoder=h264 --enable-parser=h264 --enable-demuxer=mov --enable-protocol=pipe \
  --enable-filter=scale,fps,format --enable-encoder=rawvideo --enable-muxer=rawvideo --extra-cflags=-fstack-protector-strong --extra-ldexeflags=-static
make ffmpeg
```

The decoder's arguments:

```
-hide_banner -loglevel repeat+error -nostats -protocol_whitelist pipe -threads 1 -flags low_delay -probesize 4096 -analyzeduration 0 -f mov -i pipe:0
-an -sn -dn -filter_threads 1 -vf fps=5,scale=320:240:flags=area,format=yuv420p -fps_mode passthrough -f rawvideo -flush_packets 1 pipe:1
```

Synthetic scenes: a still wall with noise gave no active cell in 25 s. After a lamp step (704 cells) the picture was quiet again within 1 s. A person-sized box that appeared 4 s after the step was
seen at once, 24 cells. Package closure of Ubuntu's ffmpeg: from the `Packages.xz` files of `noble`, `noble-updates` and `noble-security` (main and universe), without what a minimal
system already has.
