# 0017. Video analysis and false-alarm filtering

- Status: proposed
- Date: 2026-12-25
- Ticket: #813 (epic #812)
- Amends: ADR 0002 "Consequences" (connection budget: section 1 here), ADR 0003 "Decision" (decoding starts on the CPU, H.265 is not analysed: sections 1 and 2),
  ADR 0004 section 8 (new crate `decode`: section 2 here), ADR 0013 section 8 (the image gains the decoder: section 2 here),
  ADR 0007 sections 1, 4, 5, 8, 9 and 12 (the verdict: sections 6 to 8 here), ADR 0014 section 4.7 (one more pinned child process: section 2 here),
  ADR 0008 sections 1 and 10 (the sub session is permanent for an analysed camera; no recap of a filtered event: sections 1 and 7 here)
- Reserved for later: ADR 0018, recognition on the GPU (section 11 here is only the hook)

Cameras are never named. Results on real video are counts only. Each number comes from a command in Appendix A or from the source named beside it.

## Context

The cameras report motion for cloth and plants in the wind, for insects and rain close to the lens, and for lamps. Wardenlens only passes
those events on, because nothing in it decodes video. The owner ruled (2026-12-25, #812):

1. A false alarm is hidden from Recent; a "Show filtered" switch shows it with the reason. The 20 latest per camera are kept. Recording is
   never affected.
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
| Mask | places that kept moving in 6 different hours, spread over more than a day; people passing, coming near or large never train it | 4 |
| Verdict | `real` needs one good reason and is final; `filtered` needs evidence for one named reason and no doubt, also later | 5 |
| Timing | the event is stored and sent at once as `pending`; the verdict follows as an update | 6 |
| Recent | holds a pending motion card back for at most 1.5 s | 7 |

## 1. Input and camera connections

| option | result | verdict |
|---|---|---|
| **sub stream, continuous** | five streams cost 10.7 % of one core; background always warm; the verdict is mostly ready when the event opens (section 10) | **chosen** |
| sub stream only around an event | the session may take 8 s to start (ADR 0008 section 1) and the background needs 5 s more: no verdict inside R7 | no |
| main hub around an event | no extra connection, but the hub keeps about 3 s before the current GOP, less than the 5 s warm-up | no |
| main stream, continuous | 21.0 %, 21.6 % and 11.7 % of a core for three single main streams | no |
| main stream, keyframes only | 9.2 %, 6.5 % and 5.8 %, for one picture per GOP: too few to follow motion or see a streak | no |

- The analysis is an ordinary subscriber (`LiveSource::subscribe(camera, Sub, All)`) and holds the `SubLease` as long as it runs. Live view
  joins the same hub. An in-process subscriber takes no permit of ADR 0008 section 7.
- **Connections per analysed camera: two RTSP sessions (main and sub), always, plus the event channel if the camera has one.** Before: one,
  and the second on demand. ADR 0002 measured two clients per camera; a second session held for days is not measured (risk 1).
- **No verdict, so every event is shown:** no sub stream configured, a codec other than H.264 (H.265 included), B-frames, or a camera whose sub
  session is down. The analysis state names the cause (section 9).
- A camera without an event channel gets no events from this ADR. The analysis judges events, it does not raise them.

## 2. Decoder and isolation

| decoder | five sub streams | memory | delay, frame in to picture out | verdict |
|---|---|---|---|---|
| **ffmpeg 8.1.4, minimal static build, child** | 10.7 % of a core | at most 35 MiB per child, 156 MiB in all | median 121 ms, p95 137 ms | **chosen** |
| the same inside the sandbox below | 10.7 % | at most 35 MiB, 162 MiB in all | median 121 ms, p95 138 ms | **chosen** |
| distribution ffmpeg 8.0.1 (this host), child | 11.4 % | at most 58 MiB, 284 MiB in all | median 121 ms, p95 145 ms | larger, see below |
| OpenH264 crate 0.9.10, in process | 3.6 % and 7.1 % for two of the streams, without scaling (static ffmpeg with scaling: 1.6 % and 2.7 %) | 15 to 17 MiB | not measured | C++ in the process that holds the key; its README promises the Constrained Baseline profile only, our cameras send High (ADR 0002) |
| NVDEC through ffmpeg, child | 9.4 % | at most 132 MiB, 654 MiB in all, plus GPU memory (about 70 MiB per stream, ADR 0003) | median 201 ms | saves no CPU at this size, needs the GPU |

**The build.** One Docker stage builds `ffmpeg-8.1.4.tar.xz` (sha256 `8155bdaf6640bfcec206d543a152832d1737a225eb64edf7d9e4f912f0f04bac`, signature by the FFmpeg
release key `FCF9 86EA 15E6 E293 A564 4F10 B432 2F04 D676 58D8` checked on 2026-12-25) with the flags in Appendix A: the H.264 decoder, the MP4
reader, scaling and the `pipe` protocol, nothing else. The result is one static file of 6.1 MiB, LGPL-2.1-or-later, at
`/usr/local/libexec/wardenlens/ffmpeg`. The Ubuntu 24.04 package was the alternative: `ffmpeg` 7:6.1.1-3ubuntu5 needs 182 packages, 382 MiB installed,
is built with GPL parts, and had no entry in `noble-updates` or `noble-security` on 2026-12-25 while upstream had released 6.1.7.

**Isolation.** A child in the service container runs as the uid that can read the vault key and write the recordings.

| option | key and recordings out of reach | what the user operates |
|---|---|---|
| child with resource limits only | no: same uid, same files | nothing |
| second container (no network, secrets or volumes) | yes | a second service, a shared socket volume, start order, and both again in staging, promote and rollback (ADR 0013) |
| **child that locks itself in** | **yes, measured** | **nothing** |

`wardenlens decode-child` is an internal subcommand of the same binary. It runs before any configuration or key is read, limits **itself**, then replaces
itself with ffmpeg through `CommandExt::exec`. Every call is a safe function, so the crate stays under `forbid(unsafe_code)` and needs no `pre_exec`:

1. refuse to start if a descriptor above 2 is open (Landlock does not cover open files);
2. limits: address space 512 MiB, core 0, file size 0, 16 open files; priority nice 15;
3. Landlock ABI 6 as a hard requirement (it also sets `no_new_privs`): the only file is the ffmpeg executable; no TCP; no signal to a process outside;
4. seccomp as a **pass-list** of the 27 calls the pinned ffmpeg makes or may need (`PASS` in `sandbox.rs`), and four with a condition: `prlimit64` only for
   itself (pid 0), `clone` only with `CLONE_THREAD`, `prctl` only for the thread name, `clone3` answers `ENOSYS` so that the C library uses `clone`.
   Everything else is `EPERM`: opening files, sockets, new processes, shared memory, and the limits, priority or scheduling of another process;
5. empty environment; stdin, stdout and stderr are pipes. Of stderr at most 4 KiB are kept, control characters escaped, one log line per child end.

The numbers are x86_64 only; any other target reports `sandbox_unavailable`. `probe.c` in place of ffmpeg tried 29 ways out (files, `/proc`, memory, signals,
limits, scheduling, sockets, shared memory, `fork`, 600 MiB): all refused, and a thread still starts. ffmpeg decoded five clips to the same bytes inside and
outside. Landlock ABI 6 needs Linux 6.12; Docker's default seccomp profile allows the Landlock calls (moby `profiles`, `seccomp/default.json`, read
2026-12-25); the sandbox was not yet run in a container. **If a step fails, ffmpeg is not started**, the state is `sandbox_unavailable`, and every event is shown.

**On an ffmpeg update** the list is traced again (`strace -f`), and `scripts/docker-selftest` decodes a clip and runs the probe inside the sandbox of the new
image, so a missing call or a hole fails the build check. The strace test of ADR 0014 section 4.8 must see no inet socket from this child.

**Contract of the crate `wardenlens-decode`** (depends on `core`; only `cli` depends on it):

| point | rule |
|---|---|
| command | no shell, absolute path, the fixed argument list of Appendix A; no camera address, credential or text |
| input | init segment, then fragments, written one at a time. A slow child makes the subscription `lagged`, which ends it (ADR 0008 section 1). A fragment is never left out of the middle, since that would damage every picture up to the next keyframe |
| output | frames of exactly 115,200 bytes (320x240, yuv420p). Frame `k` shows media time `k/5` s; it carries the arrival time of the newest fragment at or before that. Two frames are queued at most, then the reader waits |
| ends | distinct errors: program missing, sandbox unavailable, exited (status 0 too: a damaged stream ended ffmpeg early with status 0), killed, no first frame in 10 s, no frame for 5 s while fragments arrive, short frame |
| restart | after every end: kill, reap, wait 1 s doubling to 60 s; back to 1 s after 60 s of frames. Dropping the handle kills and reaps |
| gap | a step of over 1 s in media or arrival time starts a new warm-up. ffmpeg repeats pictures across a gap, so repeats must not count as "nothing moved" |

Tests use small fake programs. The test with a real decoder is skipped with a message when ffmpeg is absent, and fails instead when
`WARDENLENS_REQUIRE_DECODER=1`. `scripts/docker-selftest` always runs the real file in the sandbox, in the image, without a GPU.

**GPU access: none in this step.** `compose.yaml` already reserves the GPU and the image is based on a CUDA image; both were put there for ADR 0003 and nothing
uses them today. They stay for step 2. A host without an NVIDIA GPU can delete the `deploy:` block and loses nothing from this ADR.

## 3. Frames, background and cells

Per frame, on the luma plane: 3x3 mean `b`; difference `d = b - g` to the background `g`; subtract the median of `d` (removes an even brightness
change); a pixel has changed if `|d - median| > 10`; then `g += r * d`.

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

Frames of the 25-frame warm-up are not valid: they neither judge nor train. The 15 frames after a light step do not train either, but they are valid: they keep the
lease of section 6 and are watched (R3). The grid code uses 1.2 % of a core per camera (prototype), about 6 % for five; with decoding about 17 % of one core.
The limits for chroma and for a plain picture come from synthetic video only: the replay task checks them on real pictures. A wrong mode only uses the other mask
version or leaves a streak visible.

**Track.** Blobs are groups of active cells that touch, diagonals included. Blobs that lie at most one cell apart in frames at most 3 apart belong to one track.
Frames with a wide change or light step add no blobs, and a light step ends all tracks. A track is **ended** when it had no blob for more than 2 frames.

## 4. The learned mask

One mask per camera and mode (day, infrared). All times here count **analysed time** (valid frames), not the clock: a **slot** is 300 s, an **hour** is 12 slots. A
clock jump or a camera that is switched off therefore changes nothing.

- **Passing track:** one of: its centre moved at least 4 cells; its largest blob has more than 24 cells; it has at least 9 frames and its median size in the first and
  the last third differs by a factor of 3 or more (the larger at least 6 cells). It never trains. All its cells, grown by one, are *crossed* in this slot.
  A track over a slot end is cut there, but what it did before still counts.
- **Hit:** a cell that is not crossed and was active in at least 4 different 10 s windows of the slot, in tracks of at least 3 frames that do not pass.
  `z = max(peak, 0.9 z + 0.1 peak)` is its usual size; `peak` is the largest blob that covered it in this slot, `z` starts at 0.
- **Hour with motion:** at least 3 of its slots hit the cell.
- A cell **enters** when its last 6 hours with motion lie within 336 hours (14 days) and the first and last of them at least 24 hours apart.
- A cell **leaves** after 720 hours (30 days) without an hour with motion. Nothing else removes it: quiet hours, calm days and motion elsewhere do not.

**How long it takes.** At best the first cloth disappears from Recent on the second day. In the data the two learned places moved in 3 of 41 and 8 of 34 sampled hours of
the week before, about 1.8 and 5.6 hours a day: **about 3 to 4 days and about 1 to 2 days**. Day and infrared are learned apart. A place that moves less than
6 hours in 14 days is never learned. Who does not want to wait adds the area by hand: that works at once.

| traffic, repeated in 3 slots of 7 hours over 30 hours (`learn_check.py`) | learned |
|---|---|
| crossing; 1 to 4 approaches per slot; approach and walk away; one 45 s approach | no |
| a visitor who stands at the door for 10 to 40 s; who walks in and stays 23 minutes, moving all the time | no |
| a near person (5x14, 4x12 cells) on a visible path of 10 to 12 cells; a 5-cell doorway | no |
| cloth beside a path that is crossed in every slot | yes, without the crossed cells |
| **a gap of 3 cells used 4 times per slot; somebody working in one place** | **yes**, residual risk 3. Not after one hour or one day of it |

Tracks that touch the edge of the picture may train: leaving them out costs 28 of 48 filtered events, because the cloth hangs at the edge.

**Effective mask.** `E = grow(learned + added) - removed - locked`; `grow` adds the 8 neighbours inside the picture. The mask of the current mode is used.

| user area | effect |
|---|---|
| **locked** | never in `E`, whatever is learned or added; learning goes on unseen |
| **removed** | what was learned there is reset at once, and nothing is learned there for 336 hours. Then the mark disappears and learning starts from zero |
| **added** | in `E` at once. Until its cells have been hit, their usual size `z` is half the cells of the connected added area, at least 3 |

A cell has one mark at most. Locking is the way to say "never again".

**Storage.** Per version and cell: the ages of 6 hours and `z` as 16-bit numbers and the count of the running hour as a byte, 15 bytes, so 23,040 for both versions, plus a
16-byte header with format version, hour and slot. The limit is 32 KiB. User areas (two bitmaps, the hour of removal per cell, the switch of section 8, a revision)
have a limit of 4 KiB and their own column. Saved at most once per slot, when something changed or an hour ended, and at a clean stop. After a restart the mask works as
soon as the 5 s warm-up is over; a crash loses at most one slot. Damaged, oversized or unknown bytes are logged once and learned again. Removing a camera
deletes its mask, because a camera added later may look elsewhere.

## 5. The rules

Only kind `motion` is judged. The judge sees the valid frames from 15 frames (3 s) before the event opened until the event closes and any second
look is over. It runs at every frame, in this order. `E` is the effective mask; cells outside it are *outside*.

| # | rule | result |
|---|---|---|
| R1 | one track has at least 2 outside cells in at least 3 frames | **real** |
| R2 | in at least 3 frames of a track, a blob that touches `E` has more than `max(2z, z + 6)` cells, `z` = largest usual size of the learned or added cells it covers or touches | **real** (much larger) |
| R0 | **doubt**, see below | **none** for good, only R1 and R2 can still change it |
| R3 | a light step happened: R4 and R5 wait. Second look: until 55 frames (11 s) after the step. At its end nothing met R0 to R2 and the picture was never plain since the step | **filtered**, `light_change` |
| R4 | a track has at least 2 cells inside `E` in at least 3 frames | **filtered**, `usual_motion` |
| R5 | infrared; an ended streak with at least 3 outside cells at its largest, not earlier than 1 s before the event; 3 frames have passed since | **filtered**, `streak` |

A **streak** is an infrared track of at most 2 frames with outside cells. While one has not ended, R3 to R5 wait.

**R0, doubt**, holds from the look-back to the end, so it also turns a `filtered` event into `none`:

- an outside track that is no streak has at least 3 outside cells in one frame;
- outside cells in at least 3 frames of any 25 (5 s), over all tracks but streaks of at least 3 cells;
- a wide change, unless a light step follows within 2 frames (a lamp that comes on slowly). This is how somebody close to the camera ends a filtered event;
- any outside cell in the 15 frames after a light step. The lamp itself and a person in its light cannot be told apart there;
- a plain picture in the second look, or light that still changes 20 s after the first step (each new step starts the second look again);
- missing or invalid frames between the open and the verdict.

R1 and R2 do not count the 15 frames after a step.

- **Entering and leaving** are R1: a track that enters or leaves has frames outside. The look-back covers what came in before the camera reported.
- **A lamp is often switched on by a person.** Two of the three real events in the data began with a light step. With the warm-up frames of
  their clips admitted (`--set WARM=0`), one is `real` 4 s after the open and the other `none` at once, so both are shown. This is why R3 is so strict.
- A slow light change (cloud) is taken up by the median and the background. If it is wide it is doubt; it never trains.

## 6. The verdict on an event

| code | `verdict` | meaning | shown |
|---|---|---|---|
| 0 | `none` | no judgement: other kind, old row, no analysis, no evidence in time, doubt | yes |
| 1 | `pending` | being judged | yes (section 7) |
| 2 | `real` | a rule said real, or a user did | yes |
| 3 | `filtered` | false alarm, with `filter_reason` 1 `usual_motion`, 2 `streak`, 3 `light_change` (append-only) | on request |

**Allowed changes:** `pending` to any; `none` to `real`; `filtered` to `real`, and while the event is open also to `none` (doubt, or the analysis is lost). `real` is final.
Everything else is ignored and counted.

**The engine stays the only writer.** Two new inputs; without them its output is what it is today:

- `Analysis { camera, at }` is a lease of 5 s, renewed every second while the frames are valid; `at` is the arrival of the newest one. A `motion` event opens as `pending` while the lease runs, else as
  `none`. When the lease ends, by failure or because the analysis hangs, every `pending` event and every open `filtered` event of the camera becomes `none`.
- `Judged { id, camera, verdict, at }` changes the event and emits one `Updated` with the whole event. An unchanged verdict emits nothing.

**Deadlines** (engine timers on the monotonic clock): `pending` becomes `none` 10 s after the open, or at 30 s if a second look is running
(the judge says so by `Judged` with `pending`). So no event stays pending because something hangs.

**After the close.** A 2 s motion closes 5 s after it stops (`hold`), a light verdict takes 11 s. The engine therefore keeps **every** closed `motion` event for 30 s after its
close, with its `pending` deadline; at most 14 per camera (the open limit gives 10 + 3 in 30 s, and one was open before). A verdict for a kept event emits `Updated` with the
end unchanged. Any other id is counted and dropped. An event closes as `filtered` only if the newest valid frame is at most 2 s old at the close, else as `none`.

**Store.** Next free migration: `verdict INTEGER NOT NULL DEFAULT 0` and `filter_reason INTEGER`, with CHECKs (a verdict other than 0 only for kind 1, a reason exactly
for code 3), and the partial indexes `events_filtered (camera_id, started_at_ms, id) WHERE verdict = 3` and `events_pending (id) WHERE verdict = 1`. Old rows get 0 and stay
visible. The upsert also writes the verdict while the row is open and never replaces a 2. For a closed row a second statement changes only the
two new columns: **from 1 to any code, and from 0 or 3 to 2**. The end time and end reason never change.

**Crash and stop.** At start-up `recover_open` also sets open `filtered` rows and all `pending` rows to `none`, at most 250 per statement. `Shutdown` does the same in
the engine. An open filtered event may have turned real in the part nobody saw.

**Retention, rule 0 of ADR 0007 section 8.** Per camera, closed filtered events beyond the 20 newest by `(started_at_ms, id)` are deleted: same writer, same
300 s timer, at most 250 rows per statement, before rules 1 to 3. **Overshoot between two runs:** 20 kept, plus what was filtered since: events opened in the last 330 s
(a pending one can be 30 s old at the earlier run), at most 10 + 33 by the open limit, plus one that was open before. So at most **64** closed filtered rows per
camera. Open events and segments are never touched. `event_counts` counts filtered rows like others.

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
| streak | 5 | median 1.0 s, latest 1.2 s | never drawn |
| light change | 0 filtered in the data; synthetic | 11.4 s | drawn at 1.5 s, leaves at the verdict |
| doubt | 7 | 5 of them within 0.6 s | drawn at the verdict, at the latest after 1.5 s |
| real | 3, none with a full look-back | when R1 or R2 is met | drawn at the verdict, at the latest after 1.5 s |

So only a filtered light change shows up and goes away. The alternative, hiding it for 11 s, would delay the person who
switched the lamp on. A verdict that arrives after the wait acts at once: filtered removes the card, real adds it. A page that loads later shows a pending event without waiting.

**A client that ignores the new fields** shows every event the socket sends and gets the default list without filtered ones.

**Seeing and reversing a wrong decision.** "Show filtered" gives the 20 latest per camera with their video. "Not a false alarm" on a card makes the event `real` for good. To
change future decisions, the card links to the mask, where the area can be removed or locked, or filtering switched off for the camera. The video is recorded in any case, also for a deleted event.

## 8. API, roles and accessibility

| route | role | rule |
|---|---|---|
| `GET /api/v1/events?show=` | viewer, admin | `shown` (default: all but filtered), `filtered`, `all`; anything else is 400. The cursor carries the choice (new cursor version); a cursor of another choice is 400 |
| `GET /api/v1/events/ws` | viewer, admin | `verdict` and `filter_reason` (or null) in every event. A change is `updated`, also for a closed event: `ended_at` tells. The snapshot holds the open events with their current verdict, filtered ones too, so a `resync` needs nothing new |
| `POST /api/v1/events/{id}/verdict` | admin | body `{"verdict":"real"}` only; through the engine for an event it holds, else by the store statement (from any code to 2); 404 if unknown, 409 for a kind other than `motion` |
| `GET /api/v1/cameras/{id}/motion-mask` | viewer, admin | grid size; learned, added, removed and locked cells of both modes; mode in use; state (`learning`, `active`, `off`, or not analysed with cause); counts since start of real, none and filtered by reason; revision |
| `PUT /api/v1/cameras/{id}/motion-mask` | admin | replaces the user areas and the switch `filter` (on or off); body at most 16 KiB; a cell outside the grid, listed twice or with two marks is 400; an old revision is 409. Works on the next frame, without a restart |

- Writes follow ADR 0009 (CSRF, `Origin`). A mask write is logged with user id, camera id and the numbers of cells, since a large added area can blind a camera.
- The UI warns when `E` covers more than 25 % of the picture. In the data it covered about 3 %.
- The mask is drawn over the live player that exists; the server makes no picture. Kinds of cells differ by pattern as well as colour, with a legend and a text
  summary. Every edit works by keyboard, and the switches have a name and a state for screen readers.

## 9. Configuration, state and failure

`[analysis] enabled` (default `true`). `false` means no sub session, no child, and `none` for every event. All other values are constants of this ADR: they describe
pictures, not a site (ARCH-7). Staging sets `false`, because every analysed camera holds one more live connection to production (ADR 0013 section 3).

| failure | effect |
|---|---|
| decoder missing, sandbox refused, crash, hang, flood, bad bytes | the lease ends, open events become `none`; restart with delay; recording, live view and events go on |
| sub session down, gap, warm-up | the same for that camera |
| store busy | the mask stays in memory and is saved later; the verdict uses the event write queue |
| analysis slower than the video | the subscription ends as `lagged`, then as for a crash |

Causes in the state: `disabled`, `no_sub_stream`, `codec_unsupported`, `source_down`, `decoder_missing`, `sandbox_unavailable`, `decoder_failed`, `warming_up`. The log names camera id and
cause once per change, never an address.

## 10. Evaluation

**Protocol, fixed here before the product code is tuned.** Input: labelled events and the recorded video, with at least 10 s before each event.

1. Learn from all video of a camera except the half of the evening that is judged (halves in time order), then swap. The learning video must be continuous and cover the days
   before, since section 4 needs 6 hours over more than a day. No event is judged with a mask that saw its slot.
2. **Filtered** means the verdict at the end of judging is `filtered`, whatever the reason. `pending`, `none`, missing video and decode errors count as **not filtered**.
3. Goal: at least 85 % of the events labelled false are filtered **and** no event labelled real is. Events without usable video are reported apart.
4. Report by label and reason, as counts. A constant changed after looking at the result needs new video for the next claim.

The replay command is `wardenlens analysis replay` in `cli`: it uses the product's own crates and opens its input read-only.

**Result of the prototype: the goal is missed.** 63 events of one evening: 3 real, 60 not real, of which 2 have no usable frames, so 58 false alarms; the goal is 50.

| mask | not real: filtered | real: filtered |
|---|---|---|
| **places taken as learned**: the other half of the evening, all rules, but one hour with motion is enough | **48 of 60** | **0 of 3** |
| all rules, 6 hours over a day, from the other half and 22 to 40 s of every few hours of the week before | 8 of 60 | 0 of 3 |

The first row says what the filter does once the cloth is learned. The second cannot be better: 75 short samples of a week do not contain the hours the rule asks for, and
no continuous video exists. Depending on where the 2 events without frames fall, the first row is 46 to 48 of 58, **79 to 83 %, 2 to 4 events short of 85 %**.

By label in the file: 41 of 44 wind (the event with nothing visible and the 2 without frames carry this label), 7 of 8 streak, **0 of 8 light**. By rule: 42 R4, 6 R5, 0 R3. The 12 that stay
visible: 8 light changes (4 moved in the 15 frames after the step, 1 other doubt, 3 R1) and 4 others (3 doubt, 1 R1). The light changes alone cost the goal; showing them is the safe side.

**What this does not show.** The constants were chosen on the same evening. Three real events are few, and their clips have less than 3 s of valid frames before the event. R2 decided no event. Three
things differ from the rules because the stored grids cannot give them: the background was not seeded again after a light step, so cells active in the 5 frames before are left out; a clip
covers one minute of its slot, so 2 windows of 10 s are asked for instead of 4; the mode and the plain picture are unknown, so every clip counts as infrared and as not plain.

**Sensitivity** (each constant changed alone, first row of the table; no real event was ever filtered):

| changed constant | filtered of 60 | reading |
|---|---|---|
| unchanged | 48 | |
| no growing; grow by two | 25; 47 | growing by one cell is needed |
| cell active from 15 or 30 pixels | 48; 40 | |
| 1 or 3 windows of 10 s in the stored minute | 48; 28 | **sensitive**; the product's 4 in 5 minutes could not be tested on these clips |
| 2, 4 or 5 slots per hour with motion | 48; 41; 16 | the clips cover at most 8 of 12 slots and a half less, so this is stricter here than in the product |
| size change of a passing track 2 or 4 | 44; 48 | 2 takes flapping cloth for a person |
| no training at the picture edge | 20 | rejected |
| R1 from 2 or 5 frames | 46; 49 | |
| streak from 2 or 5 cells, or a wait of 10 frames | 49; 47; 47 | |
| largest blob 12 to 40 cells; travel 3 or 6 cells; doubt from 2 or 5 cells, over 3 s, 10 s or the whole event; look-back 1 or 5 s; wide from 60 or 200; R2 with 3 or 12 more cells; second look until 8 s | 48 each | no influence in this data |

## 11. Hook for step 2

`trait Recogniser { fn recognise(&self, frame: &Frame) -> impl Future<Output = Result<Vec<Seen>, RecogniseError>> + Send; }` in core, called by the judge task for a `pending`
or `filtered` event. A recognised person, vehicle or animal gives `real`. No answer, a late one or an error changes nothing. All else is ADR 0018.

## Consequences

- Easier: Recent shows what matters without a click; the sub stream is decoded once for everything that comes later.
- Harder: we build and update ffmpeg ourselves. Whoever maintains the image follows ffmpeg's security page and changes the version and sha256 in one place; `docker.test.sh` checks the pin.
- Cost for five cameras: about 17 % of one core, about 160 MiB in the children, one more permanent camera connection each. The sub hubs of ADR 0008 now always exist.

## Residual risks

1. **A second session held for days** is not measured on any camera. If a camera drops it, that camera is not analysed. If it disturbs recording, `analysis.enabled = false` ends it; the wiring task checks this on the live system.
2. **Accepted by ruling 3:** a person who is inside a learned area, stays there and moves like the usual motion is filtered. So is one who is wholly inside the grown mask for the whole event and not larger than R2 allows. Locking the area prevents it.
3. **A place where people move without passing can be learned**: a gap of less than 4 cells between two hidden places, or somebody working on one spot, in at least 3 slots (4 windows
   each) of 6 hours within 14 days and over more than a day. Then the same movement there is filtered until 30 days without it. Whoever is seen outside it is still real. Locking the area prevents it.
4. The camera's clock text changes all the time. It is learned like a plant. If it covers 2 active cells or more, it can be the evidence of R4 for an event in which nothing else is visible.
5. A real thing that is visible for at most 2 frames (0.4 s) in infrared is filtered as a streak, or does not disturb a filtered event, whatever its size.
6. **The lamp shows a person who then stands still** for the whole second look: he is part of the new background, and the event is filtered as a light change. When he moves, the camera reports
   again. A lens covered by something with a pattern is not a plain picture and can be filtered the same way.
7. After a camera is turned, the old mask stays for 30 days. The user can remove it all.
8. A new native decoder reads camera data. Section 2 limits what a hole in it is worth: false pictures, so wrong verdicts for that camera, and its share of CPU and memory.

## Owner actions

Approvals needed before the decoder tasks start. Sizes and versions as of 2026-12-25 (crates.io, ffmpeg.org).

| # | what | licence | size | without it |
|---|---|---|---|---|
| 1 | program **ffmpeg 8.1.4**, own minimal build in the image; build stage only: `make`, `nasm`, `xz-utils` from Debian | LGPL-2.1-or-later; the image carries the licence text and the source address | 6.1 MiB in the image, 11.2 MiB source download | no filtering at all |
| 2 | crate **landlock 0.4.8**, with `enumflags2` and `enumflags2_derive` 0.7.12, used by `decode` | MIT or Apache-2.0 | 72 KiB, 17 KiB (source) | the decoder could read the vault key, or a second container is needed |
| 3 | crate **seccompiler 0.5.0**, used by `decode` | Apache-2.0 or BSD-3-Clause | 127 KiB (source) | a taken-over decoder could send UDP into the network and, through the limits of the service process, stop the recording |
| 4 | new direct uses of crates already in the tree: `decode` uses `tokio` (`process`, `io-util`, `time`, `sync`), `rustix` (`process`), `thiserror` and `core`; `cli` uses `decode` | as today | none | 1 cannot be connected |

GPU access: nothing now. Step 2 will need the reservation that `compose.yaml` already has; ADR 0018 asks for the rest.

## Downstream tasks

| task (epic #812) | implements |
|---|---|
| core: cell activity from frames | 3 |
| core: verdict and reason through the engine | 6 |
| decode: supervised child | 2 |
| docker: decoder in the image | 2, Owner action 1 |
| core: learned mask; core: user areas | 4 |
| index: verdict and the 20 latest; index: mask storage | 6; 4 |
| core: judge against the mask; core: streaks and light changes | 5 (R0, R1, R2, R4; R3, R5) |
| api: verdict in list and socket; api: mask routes | 8 |
| cli: analysis of the sub stream; cli: learn and judge; cli: keep the mask | 1, 9; 5, 6; 4 |
| ui: Recent; ui: live grid, recaps, timeline; ui: show and edit the mask | 7; 7; 8 |
| tooling: replay; chore: measure the labelled evening | 10 |
| ADR 0018 and the recognition tasks | 11 |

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
python3 -I rules.py <data directory> --plan half --set HOURS=1 --set SPAN=0   # sections 7 and 10, first row and sensitivity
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
-hide_banner -loglevel error -nostats -protocol_whitelist pipe -threads 1 -flags low_delay -probesize 4096 -analyzeduration 0 -f mov -i pipe:0
-an -sn -dn -filter_threads 1 -vf fps=5,scale=320:240:flags=area,format=yuv420p -fps_mode passthrough -f rawvideo -flush_packets 1 pipe:1
```

Synthetic scenes: a still wall with noise gave no active cell in 25 s. After a lamp step (704 cells) the picture was quiet again within 1 s. A person-sized box that appeared 4 s after the step was
seen at once, 24 cells. Package closure of Ubuntu's ffmpeg: from the `Packages.xz` files of `noble`, `noble-updates` and `noble-security` (main and universe), without what a minimal
system already has.
