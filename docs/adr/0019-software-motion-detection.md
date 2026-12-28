# 0019. Software motion detection

- Status: proposed
- Date: 2026-12-28
- Ticket: #845 (epic #844)
- Builds on: ADR 0017 (pictures, cells, mask, verdict), ADR 0007 (engine), ADR 0003 (GPU)
- Amends: ADR 0017 sections 1, 5 and 9 (the analysis can raise events, R4, settings: sections 3, 4 and 6 here), ADR 0007 sections 1 and 3 (source `analysis`, its times: section 3),
  ADR 0003 "Decision" (where the unsafe code runs, `auto`: section 5), ADR 0004 section 8 (crate `motion-gpu`: section 5), ADR 0014 section 4.7 (one more pinned child process: section 5)
- ADR 0018 stays reserved for recognition

Cameras are named by public model only. All numbers are from synthetic pictures (Appendix A) unless a source is named.

## Context

The RTT-8700 has no usable motion events (its catalogue entry lists no `[[events]]`), so it never appears in Recent. The owner accepted a plan (2026-12-28): Wardenlens raises motion events
itself, with five common methods, on CPU and GPU, as a library for other users too. ADR 0017 already decodes the sub stream of every camera to 320x240 at 5 fps, finds active cells (#814) and
judges events. It does not raise any.

## Decision in short

| question | decision | section |
|---|---|---|
| Interface | a method turns one smoothed picture and an order into a set of active cells; everything else is shared | 1 |
| Default method | running average (#814), until recordings show a better one | 2, 7 |
| Start and end | 3 of 5 frames move; 10 frames in a row do not | 3 |
| Too many events | the end of an event is delayed, a start is never dropped | 3 |
| Lost video | closes the event as `source_lost`; the page says "not watching" | 3 |
| Same pictures as source and judge | the mask learns from pictures only, never from events; an event inside the mask is raised **and** filtered | 4 |
| GPU | CUDA (`cudarc`, NVRTC) in one crate and one child process; not worth it for a handful of cameras | 5 |
| On by default | only for cameras from which Wardenlens gets no motion events | 6 |

## 1. The detector interface

| option | result |
|---|---|
| each method is a whole analyser | five copies of gaps, warm-up, light steps and tracks, which would drift apart |
| a method returns changed pixels | does not fit flow, which works on blocks |
| **a method returns a `CellSet`; one analyser owns the state** | **chosen**: fits all five, and the answer is 96 bytes, so it is cheap to bring back from a GPU |

```rust
/// What the analyser asks for. `Reseed`: first take the frame before this one as the background (it was a light step).
pub enum Order { Start, Reseed, Settle, Steady }

pub trait Method {                       // core, pure, no error, nothing allocated after `new`
    fn step(&mut self, picture: &Smooth, order: Order) -> CellSet;
}

impl<M: Method> Detector<M> {            // today's MotionAnalyser
    pub fn push(&mut self, frame: Frame<'_>, time: FrameTime) -> Report<'_>;    // begin, step, finish
}
impl Analyser {                          // the shared half, for a method that runs elsewhere
    pub fn begin(&mut self, frame: Frame<'_>, time: FrameTime) -> Pending<'_>;  // carries the picture and the Order
}
impl<'a> Pending<'a> { pub fn finish(self, cells: CellSet) -> Report<'a>; }
```

- **Shared:** size check, 3x3 mean, gaps, the 25-frame warm-up, mode, plain picture, light step (over 384 cells), the 15 settling frames, wide change, grid, tracks. Constants stay those of ADR
  0017 section 3. A method that a light step does not disturb simply never reports one.
- **A method supplies** its model of the background and the rule that makes a cell active.
- `Reseed` moves #814's `replace` from the end of one frame to the start of the next. The numbers are the same, and a whole frame then needs one call. This is what makes batches possible.
- **Batches and failure.** A GPU batch holds at most one frame per camera, so the order within a camera never depends on the batch. A `Pending` that is dropped (error, timeout) makes the next
  frame start a warm-up. So a failed batch is missing evidence and can never read as "nothing moved".
- The method is chosen at run time through one enum in core. Flow also offers its vectors by a method of its own; the interface does not carry them.

## 2. The five methods

`b` is the smoothed picture, `m` the median over the picture of the difference in question; subtracting it removes an even brightness change. Unless noted, a cell is active from 20 of its 100
pixels. All need the shared 25 frames of warm-up. Papers and public documentation are the only sources; no other project's code was read.

**Difference.** A pixel moves if `|b(t) - b(t-1) - m1| > 10` and `|b(t) - b(t-2) - m2| > 10`. Source: [Collins et al. 2000](https://www.ri.cmu.edu/pub_files/pub2/collins_robert_2000_1/collins_robert_2000_1.pdf), section 3.1.1.

**Average.** ADR 0017 section 3, unchanged: `d = b - g`, moving if `|d - m| > 10`, `g += r d` with `r` 0.2 while settling, then 0.03. The adaptive background is in the same section of Collins et al.

**Mixture.** Per pixel 3 Gaussians (weight `w`, mean `u`, variance `v`), sorted by `w`. `m` is the median of `b - u` of the first one.
- *Match:* the first with `w > 0` and `(b - m - u)^2 < 6.25 v` (2.5 standard deviations).
- *Moving:* no match, or the weights before the matching one already sum to more than 0.9.
- *Update:* all `w *= 1 - a`. The match gets `w += a`, `u += r (b - u)`, `v += r ((b - u)^2 - v)`, `v` limited to 16..100. Without a match the last one becomes `(a, b, 100)`. Then normalise and sort.
- `a = max(1/n, 0.002)`, `n` = frames since `Start` or `Reseed`; `r` as in Average. Something new and still becomes background after about 10 s, sooner in the first 100 s.
- Source: [Stauffer and Grimson 1999](https://www.cse.buffalo.edu/courses/cse725/peter/Stauffer_1999.pdf), equation 5, rule 9 and footnote 3 (separate rates). We differ in two points: sorted by `w`, not
  `w/s`, and always 3 components. [Zivkovic 2004](https://doi.org/10.1109/ICPR.2004.1333992) ("MOG2") varies their number, which saves time; its equations could not be opened, so it is not used.

**Census.** Compares texture, not brightness, with the background `g` of Average. For each of the 8 neighbours at distance 3: digit +1, 0 or -1 as the neighbour is brighter, similar or darker than the
centre, with a band `e = 6 + 0.04 * centre`. The digits of `b` and `g` differ only if the local contrast also moved by more than `e`. A pixel moves if at least 2 digits differ. The 3 pixels at the
border never move. Sources: [Zabih and Woodfill 1994](https://doi.org/10.1007/BFb0028345) (census), [Liao et al. 2010](https://doi.org/10.1109/CVPR.2010.5539817) (a band that grows with brightness, for background models).

**Flow.** Per cell the 10x10 block is compared with the picture two frames earlier. If the sum of absolute differences (SAD, less `m`) at zero shift is at most 400, nothing moved. Else all shifts up
to 16 pixels each way are tried, with a penalty of 6 per pixel of shift. The best must be below 70 % of the SAD at zero, else the block says nothing. A cell adds its shift per frame to the travel of the cell the block came
from; a change of sign starts that axis anew; without a vector, travel fades by 0.9. **Active** from 16 pixels of travel on one axis. With more than 115 changed blocks there is no search and the changed blocks are the result,
which bounds the time. Sources: [Jain and Jain 1981](https://doi.org/10.1109/TCOM.1981.1094950) (block matching), [Wixson 2000](https://www.cse.psu.edu/~rtc12/CSE597E/papers/salientmotionWixson.pdf) (accumulating flow of one direction).

### Measured

Sensitivity medium (section 3). "Seen" = frames in which an active cell lies at the object. "Event" = time from entering the picture to the start. Average CPU time per frame on one core.

| scene (60 s; sway 180 s) | difference | average | mixture | census | flow |
|---|---|---|---|---|---|
| **CPU per frame, mean over all scenes** | 0.9 ms | **0.7 ms** | 2.2 ms | 1.2 ms | 1.1 ms; 7.4 ms with 115 blocks searched |
| = share of a core at 5 fps | 0.4 % | 0.3 % | 1.1 % | 0.6 % | 0.5 %; 3.7 % |
| still, normal and night noise: false events | 0 | 0 | 0 | 0 | 0 |
| swaying texture, 70x70 pixels, up to 7 pixels each way: frames with active cells; false events | all; 1 that never ends | all; 1 that never ends | **12 %; 3** | all; 1 that never ends | 47 %; 18 |
| person-size, 8 pixels per frame: seen; event | 43 of 43; 0.4 s | 43; 0.4 s | 43; 0.4 s | 43; 0.4 s | 39; 1.2 s |
| the same with weak contrast | 42 of 43; 0.6 s | 42; 0.6 s | 42; 0.6 s | 42; 0.6 s | 39; 1.2 s |
| person walks past the swaying texture after 140 s | joins the open event | joins the open event | **own event, 0.4 s** | joins the open event | no start at the person |
| slow, 0.5 pixels per frame | **113 of 225**; 0.6 s | 225; 0.4 s | 225; 0.4 s | 225; 0.4 s | **0; missed** |
| fast, 40 pixels per frame | 9 of 9; 0.4 s | 9; 0.4 s | 9; 0.4 s | 9; 0.4 s | **0; missed** |
| small and far, 6x12 pixels | 214 of 217; 1.8 s | 216; 1.4 s | 217; 1.0 s | 217; 1.0 s | **42; missed** |
| even brightness step; large lamp; even drift: false events | 0 | 0 | 0 | 0 | 0 |
| small lamp (about 1/7 of the picture): false events | 0 | **1** | **1** | 0 | 0 |
| cloud over one side in 10 s: false events | 0 | **1** | **1** | 0 | 0 |

After an H.264 round trip (100 kbit/s at 5 fps) the same events were found, missed and false, except swaying: mixture 1 false event, flow 21.

- **Average stays the default.** It misses nothing here and is the cheapest. Its false events (sway, small lamp, cloud) are what the mask and the user's areas are for.
- **Mixture** is the best with plants, and still not silent. It forgets what it learned at every light step and gap.
- **Census** is the only one that no light change fooled while missing nothing. It is the first candidate for a new default. An even surface on an even wall shows only its edges.
- **Flow did not show the promised gain:** on swaying texture the block matches jump, and it misses slow, fast and small things. It is built last, is not recommended in the settings page, and #854 decides whether it stays.
- These scenes show how the methods differ, not how they do on real video. The constants of census and flow were adjusted once on the same scenes, so their results are optimistic.

**Patents** (looked up on Google Patents on 2026-12-28; its status is an estimate, and this is no legal advice): accumulated flow US 6,303,920, filed 1999, shown as expired 2019. A census-era
stereo patent of Interval Research, US 6,215,898, filed 1997, shown as expired 2017; whether it claims the census transform was not established. A block-based Gaussian mixture patent, US 7,664,329 (Honeywell), exists; **its claims were not
checked**, and our mixture works per pixel. For difference, average, block matching and Liao et al. no search was made. **ViBe stays out:** US 8,009,918 is shown as active until June 2028.

## 3. From cells to events

A pure rule set in core, one per camera, fed with every report. A frame is **moving** if it is valid and has at least `s` active cells: `s` is 4, 2 or 1 for sensitivity low, medium or high.

| situation | rule |
|---|---|
| **start** | 3 of the last 5 valid frames are moving: `Active`, stamped with the wall time of the first of them. This is 0.4 to 0.8 s after the first moving frame, inside R7. No track is asked for, because a runner can be a new track in every frame |
| **end** | 10 valid frames in a row (2 s) are not moving: `Inactive`, stamped with the wall time of the last moving frame. The engine then holds 5 s as for any source |
| **light step, mode change** | never moving, never quiet: clears the 5 frames and leaves the end count as it is. The settling frames after it count normally, so the person who switched the lamp on is seen |
| **wide change** | counts as moving. It may be a cloud, but also somebody close to the lens |
| **warm-up** | no statement. No start is possible |
| **lost video**: a gap, a decoder end, or no valid frame for 5 s | `Lost` at once, stamped with the wall time of the last valid frame. An open event closes as `source_lost`, so it says "at least this long". Never an `Inactive` |
| **video back** | `Connected` with the first valid frame; the rules start from nothing |
| **restart** | the engine closes open events (ADR 0007 section 5). After 5 s of warm-up, movement that goes on opens a new one |
| **event reached `max_open`** | the engine closes it and ignores the source until it stops (latch, ADR 0007 rule 5). In a swaying tree that would blind the camera for hours. So when the task sees this close while cells still move, it sends `Inactive`, and `Active` with the next moving frame: a new event |
| **clock** | all durations are counted in frames or on the monotonic clock. The wall clock only stamps |

**Limit per hour.** A bucket of 10 starts, one more every 120 s (30 an hour). A start takes one. **If the bucket is empty, the end waits until one is back**, at most 120 s, and keeps its true
time stamp. What moves meanwhile joins the open event, where the judge still sees it. So a flood gives longer events, not lost ones. Dropping starts instead would let a swaying tree use up the
hour and hide a person. A start after `Lost`, or after `max_open`, is allowed with an empty bucket; the engine's own limit (360 an hour, ADR 0007 rule 7) is the hard bound. The first delayed end in an hour is logged once with the
camera id, and the state shows `limited`.

**As a source.** `EventSource` gains `Analysis`, name `analysis`, code 8 (reserved in ADR 0007 section 1; the CHECK already allows it, so no migration). A catalogue entry that names it is refused: the
catalogue says what a camera sends. The kind is always `motion`. The task sends the lease of ADR 0017 section 6 before the `Active`, on the same queue, so the event opens as `pending`. If a camera also has events of its own, both sources share one event, as ADR 0007 provides.

## 4. One set of pictures as source and judge

**Who judges.** The judge and the mask always use the running average, whatever method raises the event. With the default they are the same model, run once. Another method runs beside it (0.3 % of a core more).

| option | result |
|---|---|
| judge with the chosen method | every constant of ADR 0017 would need tuning per method, and a change of method would throw away weeks of learning |
| **judge with the running average** | **chosen**: ADR 0017 stays valid. If the judge sees nothing where the other method did, that is no evidence, and the event is shown |

**Is it circular?** The mask learns from all valid frames, whether or not an event is open, and never from an event or a verdict. So a verdict cannot strengthen itself. What remains is a common blind spot: what the cells
do not show is neither raised nor judged. Only the recording has it.

| option for an event wholly inside the mask | result |
|---|---|
| do not raise it | cheaper, but the user could never see or undo a wrong decision (owner ruling 1), and a person who then enters would have no look-back |
| **raise it, then filter it** | **chosen**: it is in the database, hidden from Recent, and among the 20 latest under "Show filtered" |

| rule of ADR 0017 | meaning for an event from these cells |
|---|---|
| mask | the places that usually move. Until they are learned (1 to 4 days) everything raised is shown; an area added by hand works at once |
| R1 `real` | something moved outside the usual places. It is often true at the open, because the start asks for nearly the same. It does **not** mean that a second witness confirmed it |
| R2 `real` | much larger than usual there |
| R0 `none` | doubt, shown |
| R3 light change | only for an event that was already open: a light step raises none |
| R4 `usual_motion` | the normal end of a plant. **Amended:** a track needs `min(2, s)` cells inside `E`, not always 2. Otherwise high sensitivity raises one-cell events that no rule can filter |
| R5 streak | rare: one insect of 2 frames does not start an event |

**Long usual motion.** A tree in the wind gives one filtered event per `max_open` (10 minutes), 6 an hour. Somebody who walks past turns the open event `real` through R1. Its start time is then up to 10 minutes too early (risk 2).

**Fail open** has two halves here. If the *judge* fails, the event is shown, as in ADR 0017. If the *detector* fails, there is no event to show. So the failure itself is shown: `Lost`, the state with its cause (section 6),
and "not watching since ..." on the Cameras page and in Recent. Recording runs on, so the video exists.

## 5. GPU

| | **CUDA: `cudarc` 0.19.10** | Vulkan compute: `wgpu` 31.0.1 |
|---|---|---|
| cards | NVIDIA only | NVIDIA, AMD, Intel |
| tested on the GTX 970 | yes: same masks as the CPU over 30 frames (ADR 0003) | no |
| unsafe code of ours | yes, to launch kernels | little or none |
| container | reservation and `compute` capability exist today | also needs the `graphics` capability ([NVIDIA docs](https://docs.nvidia.com/datacenter/cloud-native/container-toolkit/1.20.1/docker-specialized.html)) and a Vulkan loader |
| kernels | CUDA C, compiled at start by NVRTC | WGSL |
| licence | MIT or Apache-2.0 | MIT or Apache-2.0 |
| | **chosen**: measured, and the owner approved it | later, if a user has another card. The `Pending` interface fits it unchanged |

**Is it worth it?** Not for a few cameras. Five cameras cost about 1.7 % of one core with the average and 5.4 % with the mixture. ADR 0003 measured 70 us per 640x480 frame on the GPU, copies included, of which the kernel took
10 us. That saves at most those few percent, against GPU memory for the CUDA context, a second process and possibly a higher idle power (both to be measured in #855). It starts to matter with many cameras: 50 with the mixture need about
54 % of a core. Therefore **`auto` means CPU** until #855 has measured where the GPU wins; that number is then recorded here.

**Upload, not GPU decoding.** The CPU has the decoded picture anyway, 76,800 bytes; 50 cameras at 5 fps are 19 MB/s. ADR 0017 section 2 measured that decoding on the GPU saves no CPU at this size.

**Where it runs.** The CUDA driver is a large native library that can crash its process, and the service process holds the vault key and does the recording. So: crate `wardenlens-motion-gpu`
(depends on `core`; only `cli` depends on it), run as **one child process for all cameras**, an internal subcommand of the same binary like the decoder child.
- The service sends luma planes with camera slot and order over a pipe and gets cell sets back. Lengths and slots are checked on both sides. At most one batch is under way, with a deadline of 1 s.
- The child starts before a runtime, configuration or key exists. Landlock lets it reach only the NVIDIA devices and libraries, and no TCP. The seccomp list of ADR 0017 does not fit CUDA. **Assumption:** Landlock with CUDA works;
  #855 proves or refutes it first. If it does not, the GPU stays off until the owner has decided.
- This crate alone does not inherit `unsafe_code = "forbid"`. It sets `deny`, repeats all other workspace lints, and each unsafe block has an `#[expect]` with a reason and a `SAFETY` comment. `scripts/gate` or `deny.toml` must keep `cudarc` out of every other crate.

**Agreement.** On all shared test scenes: at most 1 cell in 10,000 differs, at most 8 in one frame, and every start and end within one frame of the CPU's. For scale, the CPU methods in 64-bit instead of 32-bit numbers differed in at most 13 of 4.3 million
cells, at most 6 in one frame.

**Fallback.** No library, no device, compile error, out of memory, timeout or a dead child: every camera goes to the CPU version, with a new warm-up (5 s without a statement, shown as such). Logged once per cause.
Tried again after 10 minutes, at most 3 times, then not until a restart. The state names the device in use.

**Without a GPU.** Libraries are loaded at run time, so the crate builds anywhere. Tests of the protocol and the fallback use a fake child. The agreement test is skipped with a message without a GPU and fails instead when `WARDENLENS_REQUIRE_GPU=1`.
CI has no GPU, so this test runs locally before a merge of #855.

## 6. Settings and state

Cameras live in the registry, not in the TOML file, so the settings per camera are columns there, set by CLI and API like `allow_basic_auth`.

| setting | values | default |
|---|---|---|
| `motion_detect` | `auto`, `on`, `off` | `auto` = on if Wardenlens gets no `motion` events from the camera: its catalogue entry lists none, or its model has no entry. A listed channel that lacks a port or a password is a fault to repair and stays off |
| `motion_method` | `difference`, `average`, `mixture`, `census`, `flow` | `average` |
| `motion_sensitivity` | `low`, `medium`, `high` | `medium` |
| `motion_device` | `auto`, `cpu`, `gpu` | `auto` (= CPU for now) |

- An unknown value is an error that lists the valid ones, at the CLI, in the API (400) and by a CHECK in the table. `gpu` without a usable GPU is accepted and falls back, with the state saying so.
- `[analysis] enabled = false` (ADR 0017 section 9) also switches detection off; a camera set to `on` then shows `disabled`. Nothing else is configurable: the constants describe pictures, not a site.
- A change works on the next frame with a new warm-up, without a restart. An open event closes as `source_lost`. The mask is kept.
- **State per camera:** on or off and why; method; device in use; `watching`, `warming_up` or `not_watching` with a cause of ADR 0017 section 9 and since when; `limited`. The log names camera id and cause once per change.

## 7. Evaluation (#854)

- **Metrics per method:** missed movements (labelled, no event within 2 s), false events per hour, share of false events the filter removes, time to the start, CPU per frame.
- **Synthetic:** the scenes of section 2, generated by the test code. They run in the gate as pass or fail.
- **Recordings:** the same command reads a local directory with a label file (start, end, `real` or `not`). It prints counts only. Pictures, camera names and paths never enter the repository, a log or an outside service.
- **Changing the default** needs recordings of at least 3 cameras and 24 hours, by day and night, that were not used for tuning. The new method must miss no labelled movement that the average finds, give at least 30 % fewer false events that
  are still *visible* after the filter, and cost at most 2 % of a core per camera. The result is recorded in this ADR. Until then the default is the average.

## 8. Cost

| | per camera | five cameras |
|---|---|---|
| detection with the average | nothing beyond ADR 0017 | nothing |
| another method beside it | 0.4 to 1.1 % of a core (flow at most 3.7 %) | 2 to 5.5 % |
| memory | 1 to 4 MB per method (computed) | at most 20 MB |

## Consequences

- Any camera with an H.264 sub stream gets motion events, and the filter works on them.
- Whoever changes a shared constant changes five methods; the shared suite must catch it.
- In the first days a camera with plants in view shows many events. The hourly limit and areas added by hand soften this.

## Residual risks

1. The RTT-8700 often drops out (ADR 0002). While it does, nothing is detected, and each return costs 5 s. The state shows it.
2. A person who enters during a long filtered event appears with that event's start time. A split needs a change of the engine; #849 notes how often it happens.
3. Something that moves less than about a cell, or slower than the background adapts, is not raised. The video has it.
4. What stands still becomes background after about 10 s, and its place can show as moving when it leaves.
5. All measurements are synthetic. Real recordings can turn the order of the methods around; #854 checks that.

## Owner actions

**Approved by the owner on 2026-12-28** (passed on by the controller):

| # | what |
|---|---|
| 1 | crate **`cudarc`** 0.19.10 (MIT or Apache-2.0, 595 KB source), used only by `wardenlens-motion-gpu`. It brings `libloading` |
| 2 | `unsafe` code in that one crate |
| 3 | GPU use by the Wardenlens container |

**Open, needed only for #855. No CPU task waits for them:**

| # | what | without it |
|---|---|---|
| 4 | **a larger image:** NVIDIA package `cuda-nvrtc-12-9`, 63 MB to download, 217 MiB installed, under NVIDIA's CUDA licence. ADR 0003 found NVRTC in the `devel` image; that our `base` image lacks it is an assumption, to be checked first | kernels compiled to PTX in a build stage from `nvidia/cuda:12.9.1-devel` instead: no growth of the image, but a large download on the build machine, and not measured yet |
| 5 | `wardenlens-motion-gpu` also uses `landlock` (approved for `decode` only) and `rustix` | the GPU child could read the vault key file |

## Downstream tasks

| ticket | sections | change to the ticket |
|---|---|---|
| #846 | 1 | add `begin`/`finish` and "a dropped `Pending` gives a warm-up" |
| #847 | 3 | the limit delays the end and never drops a start; add the new start after `max_open` |
| #848 | 6 | columns in the registry with a migration, and CLI options, not the TOML file; also touches `index` |
| #849 | 3, 4, 6 | add blocked by #824 (verdicts); `EventSource::Analysis`, refused in the catalogue; models without an entry count as without events; R4 with `min(2, s)` |
| #850, #852, #851, #853 | 2 | build in this order; #853 (flow) last. #851: "becomes background" means under 15 % of the frames active, not none |
| #854 | 7 | add the visible false events after the filter, and the decision about flow |
| #855 | 5 | record approvals 1 to 3; needs 4 and 5; first step is Landlock with CUDA; measure where the GPU wins |
| #856 | 6 | add blocked by the new API ticket; flow is marked as experimental |
| **new** | 6 | API: `GET` and `PUT /api/v1/cameras/{id}/motion-detection` (viewer reads, admin writes, rules of ADR 0017 section 8), and `GET .../motion-detection/cells`: the newest cell set with its time, asked at most once a second by an open page |

## Appendix A: measurements

Host: Intel i5-4690K, 4 cores, load average about 10 from other work, Linux 7.0, 2026-12-28, `nice -n 15`. CPU time is the thread's own from `/proc/thread-self/schedstat`, so waiting does not count. 325 frames per scene, 900 with sway; noise of
3 grey levels (night 8). Nothing ran on the GPU. Code: `spikes/software-motion/`.

```bash
cd spikes/software-motion && ./run.sh <scratch directory>   # clean.txt: section 2; codec.txt: after H.264; wide.txt: 32 against 64 bit
```

The prototype allocates in flow and simplifies the warm-up of the event rule; the product code follows the text above.
