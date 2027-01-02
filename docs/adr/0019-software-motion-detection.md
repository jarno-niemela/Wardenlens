# 0019. Software motion detection

- Status: proposed
- Date: 2026-12-28
- Ticket: #845 (epic #844)
- Builds on: ADR 0017 (pictures, cells, mask, verdict), ADR 0007 (engine), ADR 0003 (GPU)
- Amended by ADR 0022 (#948): sections 3 and 4 (no statement while the camera turns); ADR 0022 section 6.
- Amends: ADR 0017 sections 1, 5, 6 and 9 (the analysis can raise events, R4, lost video and the crash window, settings: sections 3, 4 and 6 here), ADR 0007 sections 1, 2 and 3 (source `analysis`, a `Lost` that can wait, its times: section 3),
  ADR 0003 "Decision" (where the unsafe code runs, `auto`: section 5), ADR 0004 section 8 (crate `motion-gpu`: section 5), ADR 0014 section 4.7 (one more pinned child process: section 5)

ADR 0018 stays reserved for recognition. Cameras are named by public model only. All numbers are from synthetic pictures (Appendix A) unless a source is named.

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
| Too many events | the end of an event is delayed, a start is never dropped or delayed | 3 |
| Lost, covered or dark picture | never "no motion": the event ends as `source_lost`, the page says "not watching"; a frozen picture is noticed after 60 s | 3 |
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
  0017 section 3, so a change there changes five methods.
- `Report` also gives the spread of the cell means and whether a light step came while the picture still settled; section 3 needs both.
- **A method supplies** its model of the background and the rule that makes a cell active.
- `Reseed` moves #814's `replace` from the end of one frame to the start of the next. The numbers are the same, and a whole frame then needs one call. This is what makes batches possible.
- **Batches and failure.** A GPU batch holds at most one frame per camera, so the order within a camera never depends on the batch. A `Pending` that is dropped (error, timeout) makes the next
  frame start a warm-up. So a failed batch is missing evidence and can never read as "nothing moved".

## 2. The five methods

`b` is the smoothed picture, `m` the median over the picture of the difference in question; subtracting it removes an even brightness change. Unless noted, a cell is active from 20 of its 100
pixels. All need the shared 25 frames of warm-up. Papers and public documentation are the only sources; no other project's code was read.

**Difference.** A pixel moves if `|b(t) - b(t-1) - m1| > 10` and `|b(t) - b(t-2) - m2| > 10`. Source: [Collins et al. 2000](https://www.ri.cmu.edu/pub_files/pub2/collins_robert_2000_1/collins_robert_2000_1.pdf), section 3.1.1.

**Average.** ADR 0017 section 3, unchanged: `d = b - g`, moving if `|d - m| > 10`, `g += r d` with `r` 0.2 while settling, then 0.03. The adaptive background is in the same section of Collins et al.

**Mixture.** Per pixel 3 Gaussians (weight `w`, mean `u`, variance `v`), sorted by `w`. `m` is the median of `b - u` of the first one.
- *`Start`, `Reseed`:* the first is `(1, b, 100)`, the others have weight 0, `n = 1`; `n` rises by one before each frame is used, so the first `a` is 1/2.
- *Match:* the first with `w > 0` and `(b - m - u)^2 < 6.25 v` (2.5 standard deviations).
- *Moving:* no match, or the weights before the matching one already sum to more than 0.9.
- *Update:* all `w *= 1 - a`. The match gets `w += a`, `u += r (b - u)`, `v += r ((b - u)^2 - v)`, `v` limited to 16..100. Without a match the last one becomes `(a, b, 100)`. Then normalise and sort.
- `a = max(1/n, 0.002)`; `r` as in Average. Something new and still becomes background after about 10 s, sooner in the first 100 s.
- Source: [Stauffer and Grimson 1999](https://www.cse.buffalo.edu/courses/cse725/peter/Stauffer_1999.pdf), equation 5, rule 9 and footnote 3 (separate rates). We differ in two points: sorted by `w`, not
  `w/s`, and always 3 components. [Zivkovic 2004](https://doi.org/10.1109/ICPR.2004.1333992) ("MOG2") varies their number, which saves time; its equations could not be opened, so it is not used.

**Census.** Compares texture, not brightness, with the background `g` of Average. For each of the 8 neighbours at distance 3: digit +1, 0 or -1 as the neighbour is brighter, similar or darker than the
centre, with a band `e = 6 + 0.04 * centre`. Each picture uses its own centre for its digits. Two digits count as different only if the local contrast also moved by more than the `e` of the current picture. A pixel moves if at least 2 digits differ. The 3 pixels at the
border never move. Sources: [Zabih and Woodfill 1994](https://doi.org/10.1007/BFb0028345) (census), [Liao et al. 2010](https://doi.org/10.1109/CVPR.2010.5539817) (a band that grows with brightness, for background models).

**Flow.** Per cell the 10x10 block is compared with the picture two frames earlier. If the sum of absolute differences (SAD, less `m`) at zero shift is at most 400, nothing moved. Else all shifts up
to 16 pixels each way are tried, with a penalty of 6 per pixel of shift. The best must be below 70 % of the SAD at zero, else the block says nothing. A cell adds its shift per frame to the travel of the cell the block came
from; a change of sign starts that axis anew; without a vector, travel fades by 0.9. **Active** if the block has a vector in this frame and at least 16 pixels of travel on one axis. With more than 115 changed blocks there is no search and the changed blocks are the result,
which bounds the time. Sources: [Jain and Jain 1981](https://doi.org/10.1109/TCOM.1981.1094950) (block matching), [Wixson 2000](https://www.cse.psu.edu/~rtc12/CSE597E/papers/salientmotionWixson.pdf) (accumulating flow of one direction).

### Measured

42 scenes, sensitivity medium unless noted. "Seen" = frames in which an active cell lies at the object. "Event" = time from entering the picture to the start. Average CPU time per frame on one core.

| scene (60 s; sway 180 s) | difference | average | mixture | census | flow |
|---|---|---|---|---|---|
| **CPU per frame, mean over 42 scenes** | 0.9 ms | **0.7 ms** | 2.1 ms | 1.2 ms | 1.1 ms; 7.7 ms with 115 blocks searched |
| = share of a core at 5 fps | 0.4 % | 0.3 % | 1.0 % | 0.6 % | 0.5 %; 3.8 % |
| still, noise of 3 and of 8 levels, both as bright as day: false events | 0 | 0 | 0 | 0 (dark: see the note) | 0 |
| swaying texture, 70x70 pixels: false events at low, medium, high | 1 that never ends | 1 that never ends | **0, 0, 11** | 1 that never ends | 0, 0, 1 that never ends |
| person-size, 8 pixels per frame: seen; event | 43 of 43; 0.4 s | 43; 0.4 s | 43; 0.4 s | 43; 0.4 s | 39; 1.2 s |
| the same with weak contrast | 42 of 43; 0.6 s | 42; 0.6 s | 42; 0.6 s | 42; 0.6 s | 39; 1.2 s |
| even surface on an even wall, 12 levels apart; after H.264 | 0.6 s; 0.6 s | 0.6 s; 0.6 s | 0.6 s; 0.6 s | 0.8 s; **2.8 s, at low missed** | 1.2 s; 1.4 s |
| person walks past the swaying texture after 140 s | joins the open event | joins the open event | **own event, 0.4 s** | joins the open event | own event, 1.2 s |
| slow, 0.5 pixels per frame | 113 of 225; 0.6 s (see the note) | 225; 0.4 s | 225; 0.4 s | 225; 0.4 s | **0; missed** |
| fast, 40 pixels per frame | 9 of 9; 0.4 s | 9; 0.4 s | 9; 0.4 s | 9; 0.4 s | **0; missed** |
| small and far, 6x12 pixels: event at low, medium, high | **missed**, 1.8, 0.4 s | **missed**, 1.4, 0.4 s | **missed**, 1.0, 0.4 s | 1.4, 1.0, 0.4 s | **missed at all three** |
| three bright spots of 7 pixels, 20 apart (a coat like the wall); 30 apart | 0.6 s; 1.6 s | 0.6 s; **29.6 s** | 0.6 s; **missed** | 0.6 s; 1.0 s | 2.8 s; **missed** |
| walks in and stops: marked for how long after the stop | 0 s | 12 s | 3 s | 7 s | 0 s |
| in view for 2 frames only | **missed** | **missed** | **missed** | **missed** | 0.4 s |
| shaking object right at the lens, part or all of the picture | 0.6 s | 0.6 s | 0.6 s | 0.4 to 0.6 s | 0.6 s |
| person under a lamp that toggles every 1, 2, 3 frames | 0.6 s | 0.6 s | 0.6 s | 0.4 s | 0.6, 1.2 s, **missed** |
| even brightness step; large lamp; even drift: false events | 0 | 0 | 0 | 0 | 0 |
| small lamp (about 1/7 of the picture); cloud over one side in 10 s: false events | 0; 0 | **1; 1** | **1; 1** | 0; 0 | 0; 0 |
| large lamp that fades in within 0.6, 1, 2 s: false events | 0, **1**, 0 | 0, **1**, **1** | 0, 0, **1** | 0, 0, 0 | 0, **1**, **1** |
| clock text in the picture, not in the mask: false events | 0 | **1 that never ends** | **3** | **1 that never ends** | 0 |
| person at 30 % and 20 % of the daylight | 0.6 s | 0.6 s | 0.6 s | 0.6 s | 1.2 s |
| at 10 %: person; torch | **missed**; 0.6 s | **missed**; 0.6 s | **missed**; 0.6 s | **missed**; 0.6 s | 1.4 s; 1.2 s |
| at 10 % with one street lamp in the middle, person comes in from the dark side | 3.0 s | 2.8 s | 2.8 s | 2.8 s | 1.4 s |

**Note on noise (#852):** the scene with 8 levels of noise is as bright as day. In a dark picture the band of the census is narrow: with 8 levels of raw noise a still picture starts events at 60 levels of brightness (medium and high) and at 30 (all), and with 10 levels at 30 every frame
is a light step, so the warm-up never ends. The average is calm in both. Difference, mixture and flow, and the same after H.264, were not tried.

**Note on light (#852):** the lamps and the cloud fade out over the picture. A shadow with an edge of 8 pixels over half of it (30 % darker) starts an event for the census; the average takes it for a light step.

**Note on "slow" (#850):** the figure of the difference comes from hard edges on whole pixels: the object jumps one pixel in every second frame. With soft edges, as a lens shows them, a person 45 levels from the wall is not seen below about 0.7 pixels per frame.

After an H.264 round trip (100 kbit/s at 5 fps) the same events were found and missed at medium, up to 0.4 s earlier or later except where the table says more and for the spots 30 apart (average 18.6 s). Beside the swaying texture mixture and flow gave 1 false event each. For the mixture it is new, the price of joining blobs over an empty cell.

- **Average stays the default, but not because it is best everywhere.** Census gave no false event for any light change of these scenes (see the notes on noise and light), sees a flashing picture better and finds small things at low. But an even surface on an even wall took it 2.8 s after
  H.264, over the 2 s of R7, and at low it missed it. A visible false event can be hidden; a late or missed person cannot be repaired. The average took 0.6 s there, is the cheapest, and is the judge anyway.
  The price: **a small lamp, a cloud or a lamp that fades in gives one false event each**, and the filter does not remove it outside the mask.
- **A clock text** is one visible event per `max_open`, all day, until it is learned. The remedy exists: add its area by hand (ADR 0017 section 4), which works at once, or switch the text off in the camera.
- **Census is the first candidate** for a new default and the advice for a view with moving clouds. #854 decides on real video (section 7).
- **Mixture** is the best with plants up to medium. It forgets what it learned at every light step and gap.
- **Flow** is as quiet as the mixture with plants and the only one to see a person at 10 % light, but it misses slow, fast and small things. It is built last, is not recommended in the settings page, and #854 decides whether it stays.
- These scenes show how the methods differ, not how they do on real video. The constants of census and flow were adjusted once on some of them, so their results are optimistic.

**Patents** (looked up on Google Patents on 2026-12-28; its status is an estimate, and this is no legal advice): accumulated flow US 6,303,920, filed 1999, shown as expired 2019. A census-era
stereo patent of Interval Research, US 6,215,898, filed 1997, shown as expired 2017; whether it claims the census transform was not established. A block-based Gaussian mixture patent, US 7,664,329 (Honeywell), exists; **its claims were not
checked**, and our mixture works per pixel. For difference, average, block matching and Liao et al. no search was made. **ViBe stays out:** US 8,009,918 is shown as active until June 2028.

## 3. From cells to events

> Amended by ADR 0022 (#948): one more row: while the camera turns there is no statement, and a warm-up follows (ADR 0022 section 6).

A pure rule set in core, one per camera, fed with every report. A valid frame is **moving** if one blob has at least `s` cells or the change is wide: `s` is 4, 2 or 1 for sensitivity low, medium or
high. Cells with at most one empty cell between them are one blob. The tracks of ADR 0017 join only cells that touch, so R4 can find no track in what started an event; it is then shown. **Counted** are valid frames and further light steps (below). **Quiet** is a
valid frame that neither moves nor is blind (spread below 5, or below 6 while the state is blind).

| situation | rule |
|---|---|
| **start** | 3 of the last 5 counted frames are moving: `Active`, stamped with the wall time of the first of them. No track is asked for, because a runner can be a new track in every frame |
| **end** | 10 quiet frames (2 s) without a moving one between them: `Inactive`, stamped with the wall time of the last moving frame. The engine then holds 5 s |
| **one light step**, mode change | neither moving nor quiet; clears the 5 frames. The settling frames after it count, so the person who switched the lamp on is seen |
| **a further light step** within the 15 settling frames | **moving**, clears nothing. A lamp switched on and off gives one such frame, no event. Somebody right at the lens or a light that flashes every 2 frames or faster gives 3 such frames in 5, and that starts one. A slower light starts none by itself, but the frames between are judged as usual. Such an event is doubt (section 4) |
| **wide change** | moving. It may be a cloud, but also somebody close to the lens |
| **no statement**: a warm-up frame (start, gap over 1 s, dropped `Pending`, changed setting), or no report for 2 s while no frame that has arrived still waits | **lost video**, at once and once: `Lost`, stamped with the wall time of the last quiet or moving frame. Never an `Inactive`. If the engine is already in its hold, the event ends there as `stopped` (ADR 0007 rule 6). `Connected` follows with the first valid frame. A warm-up or a gap over 1 s also clears the 5 frames; the 2 s alone do not, because a late frame is not a lost one |
| **a hole**: reports are missing by their number, and the frames around it arrived at most 1 s apart (the gap that the analyser bridges) | the missing ones could not be seen: neither moving nor quiet. The 5 frames stay, the 10 quiet ones are counted anew, and each missing one counts for "no end in sight". A longer hole is lost video |
| **new rules** (start, changed setting, failed task) | the first signal is a `Lost`, stamped with the time of the first call, so nothing of the rules before stays active or latched. The engine shows nothing for it if the source was not active |
| **blind picture**: the spread of the 768 cell means, from their 5th to their 95th percentile, is below 5 | after 25 such frames, whether they move or not: `not_watching`, cause `picture_plain`; back to `watching` with the first frame at 6 or more; between 5 and 6 nothing changes. The detector runs on, and 3 of 5 moving frames still start an event |
| **no end in sight**: 25 frames in a row (5 s) without movement, fewer than 10 of them quiet | `Lost`, so no event hangs open in a picture at the blind limit |
| **frozen picture**: 300 equal luma planes in a row (60 s) | state `not_watching`, cause `picture_frozen`, until a plane differs. In these first 60 s it reads as calm: an open event ends as `stopped` |
| **the engine closed the event** for any reason but our own end (`max_open`, above all) | compare with the open set. **No open event of this source** (one that only the camera reports is not ours): send `Inactive` at once, whatever the cells do, or `Lost` if that was waiting, and clear the 5 frames; the normal start rule then opens the next event. **The engine has already opened a new one:** it is ours, nothing is sent, except an end that was waiting, which goes out at once. So a close gives one new event, never two, and the rule does not need to know whether the engine latches the source (shown events) or not (filtered events, #815) |
| **restart** | the engine closes open events (ADR 0007 section 5). After 5 s of warm-up, movement that goes on opens a new one |
| **clock** | all durations are counted in frames or on the monotonic clock. The wall clock only stamps |

**How the task hears of a close.** It subscribes to the event feed. At every change of a `motion` event of the camera, and after `Lagged` or the end of the feed, it takes a new snapshot of the open set, which is always the state after a whole engine step, and applies
the rule above if it thinks an event is open and that event is gone. If its `Active` was merely still on its way, the movement starts again within the hold and joins the same event.

**Limit per hour.** A bucket of 10 starts, one more every 120 s. A start takes one, unless it joins an event still in the engine's hold. **An end, `Inactive` or `Lost`, is sent only when at least one start is left**;
else it waits, at most 120 s, and keeps its true time stamp. Movement meanwhile stays in the open event: one moving frame cancels a waiting `Inactive`, 3 of 5 cancel a waiting `Lost`, since video has just come back. An end that goes out leaves the 5 frames as they are. So a start is never dropped and never waits, and a flood or
a camera that comes and goes gives fewer, longer events: at most 40 in the first hour, then 30. A `max_open` below 120 s can add to that, and so can a close by `max_open` while an end waits, by one. The state shows `limited`; it is logged once an hour.
Such an event can span moments without video.

**Time to Recent (R7).** From the first moving picture: decoder 0.14 s, start 0.4 to 0.8 s, then at most 0.5 s to the client (ADR 0007 section 10): 1.0 to 1.4 s, inside the 2 s. Recent may hold a `pending` card for up to 1.5 s more
(ADR 0017 section 7). Mostly the verdict is ready at the open; with doubt the card can take 2.9 s.

**Dark nights and covered lenses.** The limits come from the scenes: covered 1.0, with a clock text 1.1; a tenth of the daylight 3.4, with the text 3.9, where four of the five methods miss a person; a fifth 6.6 (6.5 after H.264, so the upper limit has little room) and three tenths 9.8, where all find
one; dark with one street lamp 55. A percentile ignores the few cells of a text; the deviation of ADR 0017 rises from 0.3 to 10 by it. For flow the state is too careful, since it still sees people there. A cover that lets an uneven glow through can stay
above 6 (risk 6). ADR 0017's own plain picture (deviation below 5 or mean below 20) stays what it is there: doubt in the 55 frames after a light step. As a general rule it would show every plant event of a dark night.

**Frozen picture.** After H.264 no scene had more than 2 equal pictures in a row, because noise and every key frame change some pixels. So 60 s of equal planes mean a stuck stream. **Assumption:** this also holds for a camera with
strong noise reduction; if not, it wrongly reads "not watching" in a still scene, but events still start. A frozen picture that is encoded anew, or has a running clock text, is not found (risk 6).

**As built (#847, `MotionRules` in core).** Where the table left something open:
- **Both clocks of a signal are those of the frame it speaks of**, not the wall time of that frame and the monotonic time of sending. ADR 0017 section 6 asks for it: the engine counts from one to the other, and with an end that waited two minutes
  the event that follows at `max_open` would start two minutes early.
- **A mode change while the picture settles is a further light step.** Something without colour right at the lens makes the analyser report infrared, so it cannot be told from the camera switching over. The price: a camera that hunts for its exposure
  when it switches can give an event at dusk and dawn, always shown.
- **One empty cell between cells of a blob** stays, although the tracks do not bridge it, because all numbers of section 2 were measured with it. #854 counts the plant events that stay visible because R4 found no track.
- `Lost` is sent only for an open event, and `Connected` only after a `Lost`; without an event only the state changes. New rules are the exception to both.
- **Late frames.** Frames are judged by their own numbers and arrival times, never by the present. The 2 s of silence count from the last report that was read, not from the arrival of its frame, so a host that is always behind by the same time shows one movement as one event.
  `tick` has to be told whether frames still wait, in the decoder, the analyser or a queue, and while some do there is no silence. If the answer is wrong, an event can end as lost too early. No start is lost, but movement that goes on starts another event, which can begin before that end and takes one more start.
  Only a moving frame starts an event, so late still frames do not show a movement twice.
- **Holes.** Missing reports count for "no end in sight", or a blind picture with holes would outlast the crash window of section 4.
- The spread counts in every frame, warm-ups and light steps included, so a covered lens is known as soon as the camera is back.
- Frozen: each picture is compared with the one before it, which the analyser holds anyway after the 3x3 mean. In live video the first pixels differ; a repeat costs 0.04 ms. Nothing else is kept. A hole of at most 1 s keeps the count but adds nothing to it, so a stuck stream is found although reports are lost.
- A start within the hold after an earlier end, but after a `Lost`, is a new event and takes a start.
- The rules know their event by its id. They get all open events of the camera with their sources and pick the one that has the analysis, so an event that only the camera reports is never taken for ours.

**As a source.** `EventSource` gains `Analysis`, name `analysis`, code 8 (reserved in ADR 0007 section 1; the CHECK already allows it, so no migration). A catalogue entry that names it is refused: the
catalogue says what a camera sends. The kind is always `motion`. The task sends the lease of ADR 0017 section 6 before the `Active`, on the same queue, so the event opens as `pending`. If a camera also has events of its own, both sources share one event.

These rules are a prototype in `spikes/software-motion/rules`, tested against the real engine (the frozen picture and the snapshot of the feed are not in it): the scenarios of both reviews and 1,000 random runs with wind, calm, light steps, lost video, dark pictures and a late feed, each with an engine that latches, frees or replaces after `max_open`.

## 4. One set of pictures as source and judge

> Amended by ADR 0022 (#948): `complete` is not sent when a turn is the reason for the `Lost` (ADR 0022 section 6).

**Who judges.** The judge and the mask always use the running average, whatever method raises the event. With the default they are the same model, run once. Another method runs beside it (0.3 % of a core more).

| option | result |
|---|---|
| judge with the chosen method | every constant of ADR 0017 tuned per method, and a change of method throws away weeks of learning |
| **judge with the running average** | **chosen**: ADR 0017 stays valid. What only the other method sees is doubt (R0 below), so the event is shown |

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
| R0 `none` | doubt, shown. **Amended**, for events with source `analysis`, two more cases: (a) the raising method is not the average and has a moving blob with a cell outside `E` in a frame of the event; (b) a further light step is among the moving frames that started or continued the event |
| R3 light change | one step while something usual moves. A series of steps can raise an event, but that is doubt (b), or a person walking under a flashing lamp would be hidden as `light_change` |
| R4 `usual_motion` | the normal end of a plant. **Amended:** while the event's sources are exactly `{analysis}`, a track needs `min(2, s)` cells inside `E`; otherwise 2, as before. Without this, high sensitivity raises one-cell events that no rule can filter. If a camera's own source joins, R4 is checked again with 2, and `filtered` becomes `none` if it fails |
| R5 streak | rare: one insect of 2 frames does not start an event |

**As built (#847).** The judge finds (b) itself, in the reports: a further light step in any frame from the look-back on, of the average or of the raising method. That is a little more than the moving frames that started the event, and a new event of the engine begins without the
doubt of the last one, except for its look-back. For (a) it gets the report of the raising method too, together with its own. Who raised an event comes from its sources alone, because an event can have both from its open on. A wide change that only this method sees counts as well.

**Does (a) cost much?** Not in the scenes: with a swaying plant or a clock text in `E` no method had a blob outside it in 875 and 300 frames. With a person in the dark beside them, the average had none either and flow 26 and 28 frames, so without (a)
R4 would have hidden a person whom flow had seen. `E` was a stand-in there: cells of the average, grown by one.

**Long usual motion.** A tree in the wind gives one filtered event per `max_open` (10 minutes), 6 an hour. Somebody who walks past turns the open event `real` through R1. Its start time is then up to 10 minutes too early (risk 2).

**When video is lost.** ADR 0017 section 6 turns every `pending` and `filtered` event into `none`, because the camera goes on reporting what the judge cannot see. On a camera that comes and goes that would show one false event per
drop-out. An event whose only source is the analysis makes no claim about what comes after its last frame, so **amended for these events only:**

- `filtered` **stays** if the evidence is complete: the last 25 frames were all valid, without a gap or warm-up among them (look-back included; fewer means no), and had no cell outside `E`, no blob over the limit of R2, no wide change, no light step
  and nothing of (a) and (b). When video is lost, the task sends `Judged` with `complete` once more, and only if no video has arrived that the judge has not seen (as built: below). The next lease clears it, and so does video that comes back and that nobody judges. So a judge that hangs or crashes while
  frames arrive, or is in doubt, leaves the event to become `none` as before. Such an event also closes as `filtered` when its newest frame is over 2 s old, which for all others means `none`. `pending` always becomes `none`.
- **Does this hide a movement that was seen?** A person who walks in as the picture drops has an outside cell, of the average or of the raising method, in one of these frames, so the event is shown. A person who stays wholly inside the mask is risk 2 of ADR 0017, no more than today.
- If the event waits for its end and video comes back, R0 to R2 judge every new valid frame and can still show it. The 5 s of warm-up are seen by nobody; the state says so.
- **Crash window.** ADR 0017 section 6 looks for events that closed just before a crash by their end time and allows 30 s plus `hold`. Here the close can come 5 s + 120 s later still. For rows with source `analysis` the window is **30 s + `hold` + 127 s** (corrected by #819: a blind stretch followed by silence takes 2 s more than 125), with 60 s for `hold` as in ADR 0017. A host that reads frames late finds a loss later by as much. There is room: `Lost` closes without a `hold`, so those 60 s are free then.

**As built (#858).** One rule: the evidence is complete only if every piece of video that arrived before the loss came out of the decoder as a valid frame and was judged, and none has arrived since. Anything else is doubt. Where the text above left something open:
- **Video is lost** when no report has come for **1.5 s**, **no video for 1 s**, and none has arrived that the judge has not seen. Frames alone do not show that: a decoder that finds nothing it can decode, hangs or starves gives none either. So the decoder's supervisor
  also counts what goes in (`Intake` in `wardenlens-decode`). Each frame that came out of the decoder must have its report, and the judge must have read them all; the decoder must count as empty; and no video may have gone unseen after the last frame. That is before the 2 s after which the rules (section 3) send `Lost`, so the engine has `complete` when the event closes.
  If it hears of the loss first, with a newest frame over 2 s old, it shows the event. A gap in the video that is noticed without such a silence (damage, a restart of the decoder in less than 1.5 s) is doubt, as before.
- **When the decoder counts as empty.** ffmpeg holds the newest 0.1 to 1.8 s back for as long as it runs. That is normal and no doubt, or no loss would ever be complete: it counts as empty while it holds no more video than at the longest of its last 25 frames, at most 1.8 s, and no write to it is under way.
  What it still holds then comes out when the session ends, up to 10 s later. The judge judges these frames too and shows the event if they are against it. They are no return of the camera, so they do not renew the lease while an event of the analysis waits; for a camera with its own detection they do, as before.
  The input of the decoder is **not** ended at the silence, which would give these frames at once: a stall of 1.5 to 10 s, in which the session goes on today, would then cost every camera a new decoder with a wait of 1 s, doubling to 60 s when it happens again, and the video of that time.
- **Video went unseen** in each of these cases:
  - It arrived for longer than that normal delay and 0.2 s more without a frame. Bursts more than 1 s apart count by the length of their video.
  - A frame of the last video before a gap or before the end of the input is one that nobody can judge (late or damaged). The copies with which ffmpeg fills a gap show nothing new and do not count.
    So a camera that stalls for 1 to 10 s and goes on **in the same session** shows its event: only the new video pushes out what the decoder held back, and that is marked as late (ADR 0017), which starts a warm-up. A camera whose connection breaks, or that is silent for longer, ends the session, and its event stays filtered.
  - A decoder session ended by anything but the end of the video, or before its last picture came out, or with a frame that was not given out. That the analysis gives its session up is the end of the video only if none came in the last second.
  - A new session had its video within 1 s of asking, so that some ran while no decoder took it.

  After the last frame before a loss, this means that `complete` is not sent. After the loss it takes `complete` back at once, without waiting for a report, also for events that closed up to 30 s ago: they become `none`.
- **The 25 frames** all belong to the event or its look-back of 15, so an event needs 10 frames of its own. They count from the last frame with a cell outside `E`, a blob over the limit of R2 or a blind picture (spread below 5, or below 6 after a blind one); every other doubt shows the event anyway.
- **When video comes back**, the warm-up of the new video right after a loss with complete evidence is no doubt, or it would show every event that waits for its end. A lost report, a second warm-up or any other doubt is, and the 25 frames start anew. The first valid frame renews the lease at once, which clears `complete` in the engine.
- **When video comes back and nobody judges it**, `complete` ends without the judge. A second task beside it tells the engine when a fragment arrives after 1 s or more without one. If no valid frame was judged **10 s** later (one warm-up of 5 s fits in, a second does not), the event becomes `none`. The engine counts on its monotonic clock,
  from the first such fragment since the last valid frame, so video that comes and goes does not put it off. The end of the judge ends `complete` too: the engine finds its channel closed at the next tick (250 ms).
- **What this does not see:** video that the camera sends while the analysis has no session with it (the rest of 1 to 15 minutes after repeated losses, the 10 s after the main stream came back), or that begins and ends within one wait of the decoder (at most 60 s). The decoder's side knows nothing of it. The same holds for pictures that the hub drops: after a lost packet or an oversize picture it leaves out everything up to the next keyframe (up to 4 s on the sub streams of ADR 0002, longer if packets are lost again) and tells nobody, so a connection that breaks in that time looks like a clean end of the video. #849 closes both before it raises the first event (its row in the table of tickets).
  Also the very last moment: the hub gives a picture out when the next one arrives, so the last one before a loss never reaches the decoder, or only with the return of the camera; and at the end of its input ffmpeg rounds to its five frames per second, which leaves up to 0.2 s out.
- **Closed events.** The engine keeps an event for 30 s after its close and would show it when the lease ends in that time. So the judge remembers the events it has judged to their end with complete evidence, at most 14, and names them again too.
- **What still shows such an event:** a stop, and a crash while the engine keeps it (the crash window above). Also another word of the judge without `complete`, a refused one included, and a source that joins: at once if the lease is over, in the message of the join.
- The event that follows one closed at `max_open` during lost video opens as `none`: nobody judges it.

**Fail open.** If the *judge* fails, the event is shown, as in ADR 0017. If the *detector* fails, the failure itself is shown: the state with its cause (section 6) and "not watching since ..." on the Cameras page and in Recent. The video exists.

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

**Is it worth it?** Not for a few cameras. Five cost about 1.7 % of one core with the average and 5.2 % with the mixture; ADR 0003 measured 70 us per 640x480 frame on the GPU, copies included. So it saves at most those few percent, against
GPU memory, a second process and possibly a higher idle power (measured in #855). 50 cameras with the mixture need about 52 % of a core. **`auto` means CPU** until #855 has measured where the GPU wins; that number is then recorded here.

**Where it runs.** The CUDA driver is a large native library that can crash its process, and the service process holds the vault key and does the recording. So: crate `wardenlens-motion-gpu`
(depends on `core`; only `cli` depends on it), run as **one child process for all cameras**, an internal subcommand of the same binary like the decoder child.
- The CPU has the decoded picture anyway (50 cameras: 19 MB/s), and ADR 0017 section 2 found no gain in decoding on the GPU. So the service sends luma planes with camera slot and order over a pipe and gets cell sets back. Lengths and slots are checked on both sides. At most one batch is under way, with a deadline of 1 s.
- **Sandbox.** From ADR 0017 section 2: refuse root and any descriptor above 2; nice 15; core and file size 0; the task limit; Landlock as a hard requirement with no TCP and no signal to other processes; empty environment except
  `CUDA_CACHE_DISABLE=1`, so nothing is written; pipes only, stderr capped at 1 MiB; kill and reap. Different: Landlock also allows reading the NVIDIA libraries and using the NVIDIA devices; no address space limit, since CUDA reserves far more than it
  uses; seccomp is a deny list, because the driver's calls are not known: `socket` for every family but `AF_UNIX` (so no TCP, UDP, raw or netlink), `io_uring_setup`, `ptrace`, `process_vm_*`, `execve`, `execveat`, limits or priority of other processes, and every call
  of a foreign architecture or with an x32 number. Landlock does not cover `AF_UNIX` sockets with a path: #855 first tries without `AF_UNIX`; if CUDA needs it, no such socket may be reachable in the container.
  The strace test of ADR 0014 section 4.8 must see no inet socket from it.
- **Without this sandbox there is no GPU.** That CUDA runs inside it is an **assumption**; #855 proves or refutes it first.
- This crate alone does not inherit `unsafe_code = "forbid"`. It sets `deny`, repeats all other workspace lints, and each unsafe block has an `#[expect]` with a reason and a `SAFETY` comment. `deny.toml` bans `cudarc` with this crate as the only wrapper. Features as in ADR 0003: defaults off, `std driver nvrtc dynamic-loading cuda-12090`.
- **Miri (SEC-1).** Miri cannot run calls into the driver, so it covers the protocol and everything around a fake launcher, but no unsafe block. For those the substitute is the agreement test on a real card. This is an exception to SEC-1 and needs the owner (action 6).

**Agreement.** On the shared test scenes: at most 3 cells in 10,000 differ, at most 8 in one frame, and every start and end within one frame of the CPU's. For scale, the CPU methods in 64-bit instead of 32-bit numbers differed in at most 6 cells of a frame in the ordinary scenes (2 in 10,000 at worst, mixture with a clock text), but the mixture
in 46 of a frame, and 0.4 % of all cells, when the whole picture shakes. So for the scenes at the lens and with flashing light only the starts and ends count, not the cells. Whether those agree there was not compared.

**Fallback.** No library, no device, compile error, out of memory, timeout or a dead child: every camera goes to the CPU version, with a new warm-up (5 s without a statement, shown as such). Logged once per cause.
Tried again after 10 minutes, at most 3 times, then not until a restart. The state names the device in use.

**Without a GPU** the crate still builds, and a fake child tests protocol and fallback. The agreement test is skipped with a message, or fails if `WARDENLENS_REQUIRE_GPU=1`; CI has no GPU, so it runs locally before a merge of #855.

## 6. Settings and state

Cameras live in the registry, not in the TOML file, so the settings per camera are columns there, set by CLI and API like `allow_basic_auth`.

| setting | values | default |
|---|---|---|
| `motion_detect` | `auto`, `on`, `off` | `auto` = on if Wardenlens gets no `motion` events from the camera: its catalogue entry lists none, or its model has no entry. A listed channel that lacks a port or a password is a fault to repair: it stays off, and the page says "not watching" with that cause. Only the channel that the service uses counts: if a vendor channel with motion has no port and the service therefore uses ONVIF, whose list has no motion, it is on |
| `motion_method` | `difference`, `average`, `mixture`, `census`, `flow` | `average` |
| `motion_sensitivity` | `low`, `medium`, `high` | `medium` |
| `motion_device` | `auto`, `cpu`, `gpu` | `auto` (= CPU for now) |

- An unknown value is an error at the CLI, in the API (400, both list the valid ones) and by a CHECK. `gpu` without a usable GPU is accepted and falls back, with the state saying so. `[analysis] enabled = false` (ADR 0017 section 9) also switches detection off; a camera set to `on` then shows `disabled`. Nothing else is configurable: the constants describe pictures, not a site.
- A change works on the next frame with a new warm-up, without a restart, and counts as lost video. The mask is kept. Every change by CLI or API is logged with user, camera id, old and new value, because it can blind a camera.
- **State per camera:** on or off and why; method; device in use; `watching`, `warming_up` or `not_watching` with a cause and since when; `limited`. Causes are those of ADR 0017 section 9 plus `picture_plain`, `picture_frozen` and `no_event_channel`. The log names camera id and cause once per change.

## 7. Evaluation (#854)

- **Metrics per method**, at each sensitivity: missed movements (labelled, no event within 2 s), false events per hour, share of false events the filter removes, time to the start, CPU per frame.
- **Synthetic:** the scenes of section 2, generated by the test code. They run in the gate as pass or fail.
- **Counts from real cameras:** drop-outs per hour, filtered events that lost video turned visible, and long events that R0 made visible (risk 7).
- **Recordings:** the same command reads a local directory with a label file (start, end, `real` or `not`). It prints counts only. Pictures, camera names and paths never enter the repository, a log or an outside service.
- **Changing the default** needs recordings of at least 3 cameras and 24 hours, by day and night, that were not used for tuning. The new method must miss no labelled movement that the average finds, give at least 30 % fewer false events that
  are still *visible* after the filter, and cost at most 2 % of a core per camera. The result is recorded in this ADR. Until then the default is the average.

## 8. Cost

| | per camera | five cameras |
|---|---|---|
| detection with the average | nothing beyond ADR 0017 | nothing |
| another method beside it | 0.4 to 1.0 % of a core (flow at most 3.8 %) | 2.2 to 5.2 % |
| memory | 1 to 4 MB per method (computed) | at most 20 MB |

## Consequences

- Any camera with an H.264 sub stream gets motion events, and the filter judges them. How many it removes is only known for events that cameras raised themselves. In the first days a camera with plants or a clock text in view shows many events. Areas added by hand soften this; the hourly limit only bounds the number.

## Residual risks

1. The RTT-8700 often drops out (ADR 0002). While it does, nothing is detected, and each return costs 5 s. How often its video drops is not measured; #849 counts it.
2. A person who enters during a long event joins it, with its start time. If it was filtered, it appears then; if it was already shown, no new card appears. A split needs a change of the engine; #849 notes how often it happens.
3. Something that moves less than about a cell, or slower than the background adapts, is not raised. The video has it.
4. What stands still becomes background after about 10 s, and its place can show as moving when it leaves.
5. **Brief or patchy:** spots 30 pixels apart, as of a coat like the wall, are found late or not at all at medium; `high` finds them. Something large that is visible in only 2 frames (0.4 s) starts no event. A rule for 2 frames would also start one for every insect and raindrop at the lens; no number here could show that it costs nothing.
6. A frozen picture reads as calm for 60 s, and for ever with noise, a new encoding or a running clock; so does a cover with an uneven glow.
7. R0 counts doubt over the whole event and was tuned on short ones. Events of 10 minutes collect more, so more usual motion stays visible than ADR 0017's numbers suggest. A lamp switched on and off during a plant's event also shows it (b).
8. All measurements are synthetic. Real recordings can turn the order of the methods around; #854 checks that.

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
| 5 | `wardenlens-motion-gpu` also uses `landlock`, `seccompiler` (approved for `decode` only) and `rustix` | no GPU: the sandbox is a condition |
| 6 | SEC-1 of the coding guidelines: Miri covers this crate without its unsafe blocks, and the agreement test on a real card replaces it there | no GPU, or CUDA from a separate program outside this repository |

## Downstream tasks

| ticket | sections | change to the ticket |
|---|---|---|
| #846 | 1 | add `begin`/`finish`, "a dropped `Pending` gives a warm-up", the spread of the cell means, "step while settling" |
| #847 | 3 | the limit delays an end and never a start; the level rule after a close; blind, frozen and lost pictures; blobs with a gap of one cell; tell the judge of further light steps. Port the tests of `spikes/software-motion/rules` |
| #848 | 6 | columns in the registry with a migration, and CLI options, not the TOML file; also touches `index`; log every change |
| #849 | 3, 4, 6 | add blocked by #824; `EventSource::Analysis`, refused in the catalogue; models without an entry count as without events; the close from the feed, also after `Lagged`; count drop-outs; tell the judge when the sources of an event change, and `tick` whether frames wait, those in the decoder too; count and show lost reports, because with most of them lost a start can be missed while the state says watching; what the judge does if the raising method has no report for a frame; **before the first event is raised**: the hub tells its subscribers when it dropped a picture, that wakes the judge and counts as unseen video; a session after a loss counts as unseen video unless the sub connection was known to be down for the whole time between. That covers every give-up (the main stream lost, the rests of 1 to 15 minutes), the 10 s of settling and the waits for a decoder of up to 60 s. Video of the main stream, or for another holder of the sub stream, while the analysis has no session counts as `VideoArrives`; an unknown state is doubt; all this also for events closed up to 30 s ago. Tests from both sides: main returns and sub does not, main drops and sub goes on, video that comes and goes within one decoder wait: `none`; both silent: filtered; cells that the user does not watch (ADR 0017 section 4, #942) shall raise no event: the detector gets the frames without them. The judge keeps getting its whole frames: who comes from these cells into `E` and is seen only by the detector, or by both together, is `OnlyDetector` already |
| #858 (after #815) | 4 | `Judged` gains `complete`, sent when video is lost and only for the last delivered frame; what the end of a lease does if the sources are exactly `{analysis}` |
| #819 | 4 | crash window of 30 s + `hold` + 127 s for rows with source `analysis` |
| #820, #824 | 4 | R4 with `min(2, s)` only for `{analysis}`, tested with a camera event at `high`; doubt (a) and (b); complete evidence. Scenes: plant or clock in `E` and a person only flow sees; a person under a lamp that toggles every frame for 9 s |
| #850, #852, #851, #853 | 2 | build in this order; #853 (flow) last. #851: "becomes background" means under 15 % of the frames active, not none |
| #854 | 7 | add the visible false events after the filter, all scenes of section 2, the counts, and the decision about flow; the plant events that stay visible because R4 found no track; a dark noisy scene after H.264, for the band of the census |
| #855 | 5 | record approvals 1 to 3; needs 4 to 6; first step is CUDA in the sandbox; measure where the GPU wins |
| #856 | 6 | add blocked by #857 (API); flow is marked as experimental |
| #857 | 6 | API, rules of ADR 0017 section 8: `GET /api/v1/cameras/{id}/motion-detection` (viewer), `PUT` (admin, logged), and `GET .../motion-detection/cells` (viewer): the newest cell set with its time. The server allows one a second per principal and camera, else 429 |

## Appendix A: measurements

Host: Intel i5-4690K, 4 cores, load average about 10 from other work, Linux 7.0, 2026-12-28, `nice -n 15`. CPU time is the thread's own from `/proc/thread-self/schedstat`, so waiting does not count. 325 frames per scene, 900 with sway; noise of
3 grey levels (night 8). Nothing ran on the GPU. Code: `spikes/software-motion/`.

```bash
cd spikes/software-motion && ./run.sh <scratch directory>   # clean.txt: section 2; codec.txt: after H.264; wide.txt: 32 against 64 bit
cd rules && cargo test --locked                            # section 3 against the event engine
```

