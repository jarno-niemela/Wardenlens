# 0022. Cameras that turn: protocol, moves, rights and the learned mask

- Status: proposed
- Date: 2027-01-02
- Ticket: #948 (epic #945). The owner gave four rulings on 2027-01-01 (below).
- Builds on: the protocol notes of #946: `docs/protocols/baichuan.md` ("the note"; 7.8 to 7.21 and the questions Q12 to Q31), `reolink-http.md`, `onvif-ptz.md`
- Amends: ADR 0012 sections 3.4, 5.1, 9 and 11 (sections 1, 2 and 5 here), ADR 0009 sections 6.2 and 6.4 (section 4), ADR 0020 sections 4, 6, 9 and 11 (section 4), ADR 0021 section 7 (the bound of the log, section 4),
  ADR 0017 sections 4, 5, 6 and 8 and risk 7 (section 6), ADR 0019 sections 3 and 4 (section 6), ADR 0007 section 7 (section 8), ADR 0010 section 5 (one more header, section 9)

0018 stays reserved. No camera was contacted for this ADR and nothing was measured. The code was read at `d81e34bb`. It approves no new dependency.

**How to read the numbers.** **(S)** marks a starting value: our choice, not measured. **(assumption, Qn)** marks a statement that rests on an open question of the note. The table "Assumptions" says what changes if the
answer is another one. #956 measures on a camera and amends this ADR.

## Context

A camera that turns moves on its own: tracking and the return to a home position can be on from the factory. The owner wants every feature that the protocol supports in the web UI. Three things make this harder than a setting:

- **A move has no end of its own** (note 7.10). The camera turns until it gets `stop` or reaches its mechanical limit. Whoever starts a move must make sure that it ends.
- **The learned mask belongs to one view** (ADR 0017 section 4). After a turn it covers other things, and could hide a person.
- **The event session stops reading while the event queue is full.** The pump in `wardenlens-cli` waits for room before it calls `next` again, and nothing in `BaichuanSource` runs between two calls. A stop sent that way would wait too.

**Owner rulings of 2027-01-01**

| # | ruling |
|---|---|
| O1 | One press by an admin is enough for tracking, home position, infrared, light mode and saved positions, logged with old and new value. Network settings keep ADR 0012 section 9 |
| O2 | One right for all cameras covers turning, positions, patrol, light, siren and talk. Lasting settings stay with admins |
| O3 | The page may use the microphone while Talk is held, over HTTPS only, and nothing is stored. A short talk test is allowed |
| O4 | The camera may be tested in daylight: a slow turn with one cut of the connection. No siren, no change of settings |

## Decision in short

| question | decision | section |
|---|---|---|
| Protocol | Baichuan only | 1 |
| Session | the open event session; no control ever causes a login; without a session the answer is `camera_offline` at once | 2 |
| Moves | a lease of 1.5 s that the page renews; 30 s per press at most; the driver stops the camera by itself and checks that it stands | 3 |
| Crash | an open move is written to the index before it is sent, so the next start stops the camera | 3 |
| Rights | one new right, `control_cameras`, for a user and for an API key | 4 |
| Settings | five kinds are written directly; everything else keeps ADR 0012 section 9 or is not written | 5 |
| Mask | one normal view per camera; anywhere else, while turning and in doubt nothing is hidden and nothing is learned | 6 |
| Siren | one to three sounds that end by themselves; there is no "on" and no "off" | 1 |

## 1. Protocol

| option | verdict |
|---|---|
| **Baichuan** | **chosen**: the session is open already, and it carries every feature (note 7.21) |
| HTTP API | no: off by default, and it sends the password itself |
| ONVIF for moves only | no: a second service and login. It is the only one with a time-out in the camera, so it comes back if Q14 shows that a camera turns on after a lost connection **and** the owner does not accept that |
| a short Baichuan session per action | no: every press would cost a login of the budget of ADR 0012 5.1 |

**Every feature of the note, 7.21 and 7.20.** "Not supported" is what the page says, with the reason. "Later" means: not supported until #981 has described it and an amendment offers it.

| feature | messages | decision |
|---|---|---|
| abilities | 199, 151 read | yes, section 7 |
| pan, tilt, stop | 18: `left`, `right`, `up`, `down`, `leftUp`, `leftDown`, `rightUp`, `rightDown`, `stop` | yes, section 3. Small first letter for every command, never mixed (assumption, Q12) |
| speed | 18 `speed`, 1 to 64 | yes, if the camera reports it. Three steps on the page: 10, 32, 64 (S) |
| turning without an end | 18 `auto` | **not supported**: a lost connection could leave it turning for ever (assumption, Q14) |
| zoom, focus to a position | 294 read; 295 `zoomPos`, `focusPos` | yes, inside the range of 294. It ends by itself. `zoomInc`, `zoomDec`, `focusInc`, `focusDec` are not sent: they need a stop |
| autofocus | 224 read; 225 write | shown. Not written until owner action 1 is answered |
| point and zoom to a rectangle | 445 | **not supported**: two forms with different meanings, a wrong one aims wrongly (Q28) |
| saved positions: list, go to, save | 190 read; 19 `toPos`, `setPos` | yes |
| saved positions: delete | 19 `delPos` | **not supported**: one source, no client is known to send it (Q29). The Reolink app can |
| patrol: list, start, stop | 64 read; 18 `startPatrol`, `stopPatrol` | yes |
| patrol: change | 20 | **not supported**: as above (Q29) |
| home position | 332 read; 331 `setGrd`, `toGrd` | yes |
| tracking, and its method | 299 read; 300 write | yes |
| tracking limits | 434, 435 | **not supported**: unit and range unknown (Q15) |
| tracking schedule | 436, 437 | **not supported**: one source, not described |
| infrared | 208 read; 209 write | yes. Whether there is a lamp cannot be read (Q24) |
| status light | 208 read; 209 write | shown. Not written until owner action 1 is answered |
| white light for a while | 288; 291 pushed | yes, 180 s at most (S), see below |
| light mode | 289, else 438 read (assumption, Q20); 290 write | yes: off, automatic, on at night. Other modes are shown, and set in the Reolink app. Brightness is in the same document: shown, not written until owner action 1 is answered |
| siren | 263, mode 0 only; 547 pushed | yes, 1 to 3 sounds |
| talk | 10 read; 201, 202, 11 | yes, section 9, after Q19 and Q22 |
| people, vehicles, animals | 33 pushed; 600 and 696 pushed | yes, section 8 |
| turning or not, position | 433 read; 542 and 723 pushed | yes, sections 3 and 6 |
| calibration | 341 | later. It runs to the limits and changes the view |
| switch services on | 37 read; 36 write | ADR 0012 section 9, unchanged |
| picture settings, day and night | 26, 25, 296, 297 | later. Mirror and flip change the view (section 6) |
| privacy mode | 574, 575, 623 | later, and only with a decision of its own: it switches the recording off |
| masked areas; volume; siren on detection | 52, 53; 264, 265; 232, 231 | later |
| settings of the detection | 342, 343 | later |
| line, zone and lingering detection | 527 to 532 | later: only named in the note |
| tamper alarm | 763, 764 | later: only named in the note |
| a setting was changed elsewhere | 580 pushed | later. Until then the page reads again when a panel opens |
| a second lens (sub-channel) | | **not supported**: channel 0 only |

**Message subset (amends ADR 0012 5.1).**

- **Sent in addition:** 10, 11, 18, 19, 64, 151, 190, 199, 201, 202, 208, 209, 224, 263, 288, 289, 290, 294, 295, 299, 300, 331, 332, 433, 438. 225 joins with owner action 1.
- **Read in addition when pushed:** 291, 542, 547, 723; 600 and 696 only if #956 sees them. Every other id is still skipped unread and counted.
- **Message 58 is never built.** It returns the user list, with a `password` element in the public example. A test lists the ids that can be built and compares them with this section.
- A request per channel carries the extension with `channelId`. Binary payloads are sent in message 202 only, and received ones are still never read.
- **Never repeated by the driver:** 18 (except `stop` and `stopPatrol`), 19, 295, 331 with `toGrd` or `needSetPos` 1, 263. Writes of settings are not repeated either; they are read back (section 5).

**Siren.** Mode 0 with `playTimes` 1 to 3, so it ends after about 15 s, whatever happens to the connection. There is **no "off"**: on the firmware that is known "off" alone does nothing, and the way round it starts an endless siren for a moment
(note 7.16, Q23). The page says before the press that the sounds cannot be cut short. One use per camera in 30 s (S) over all users; the next one is `429` with `Retry-After`.

**White light for a while.** The driver does not rely on `duration` (Q31): it keeps its own deadline, sends "off" then, at most 3 times, and looks at 291. If the session was lost meanwhile, "off" goes out after the next login, behind a stop. It is not remembered over a crash
(risk 6). The page shows the reported state, not the one that was pressed.

## 2. Session

**The connection gets an owner.** The Baichuan session runs in a task of its own that nobody has to poll. `next` only takes finished items from its queue.

- The task writes requests, reads frames, and holds all timers of section 3. None of them lives in the API or in the page.
- **A full intake delays no stop.** Signals wait in the queue of the task, 64 at most (S). When that is full too, the task stops **reading**, as today, so no signal is lost; it goes on **writing** stops. Silence counts against the camera only while the task reads.
- A request is written whole or the connection ends. Dropping the caller's future does not touch the connection.

**Requests**

| rule | value |
|---|---|
| order of writing | 1. stop; 2. "off" of the light; 3. keep-alive; 4. the position read of a stop or of an event; 5. the rest in order of arrival |
| a stop waits for | the one write under way, never for an answer |
| one write | 10 s as today; **1 s while a move is open** (S), then the connection ends |
| other requests under way per camera | 8 (S); the next one is refused with `camera_busy`. Stops and the reads of the driver itself do not count |
| answer | matched by message id, channel byte and number; 10 s, then `no_answer`. A late answer is counted and dropped |
| any other status than 200, no answer, an unreadable answer | a typed error for that request. **The event session goes on**; only the failures of today end it, and the one of section 3 |

**No control causes a login,** shortens a backoff, or resets a login count. The limits of ADR 0012 5.1 and 5.4 stay as they are, also while a camera may still be turning.

| session | a control gets |
|---|---|
| logged in and subscribed | it is sent |
| connecting, waiting for the next try, or held back by the login limits | `camera_offline` at once. It is **never queued**, so nothing moves later without anybody looking |
| login refused, or connection denied | `camera_offline` at once; `GET .../controls` names the cause |
| lost while the request was under way | `camera_offline` if no byte was written, else `no_answer`: it may have been carried out |
| the camera has no Baichuan event session | `not_supported` |

A stop that meets `camera_offline` needs no queue either: if a move of ours is open, section 3 stops it after the next login by itself.

**The auxiliary slot of ADR 0012 3.4** is not used by any control, and its lock is not taken. It stays for changes of network services, which need their own login. At most two sessions per camera, as before. Such a change may restart the services of a camera, so the two exclude
each other: no move starts while a change of that camera is `applying` or `reverting` (`camera_busy`), and such a change does not start while a move is open.

**Recording** uses its own RTSP session and is not touched. The worst that a control can do is to end the event session, which then reconnects.

## 3. Moves

**A press** is one holding of a button. The page gives it a random id. The first request starts the move; the same request with `renew: true` extends it; the stop request ends it.

| value | | reason |
|---|---|---|
| renewal | every 500 ms (S) | |
| lease | 1.5 s after the service **received** the last renewal (S) | two renewals may be lost. A renewal that was held up inside the service does not count as newer than it is |
| longest press | 30 s (S) | then let go and press again. Renewals do not extend it |
| stop without an answer | again after 1 s, 3 in all (S) | |
| between two position reads | at least 2 s | the note, 7.10 |
| new moves | 20 in 10 s per login (S), then `429` | renewals and stops do not count |

All times are monotonic.

| option | verdict |
|---|---|
| renewals over HTTP | **chosen**: each one is checked for login, right and CSRF, so a right that is taken away ends the move within the lease |
| a WebSocket for steering | no: its login is looked at only every 30 s or when woken |
| one press is one fixed step | no: with an unknown speed a step is too long or too short |
| no lease, only the stop of the page | no: a page that dies leaves the camera turning |

**Starting a move**

1. Check right, staging (section 5), session, who steers, limits.
2. **Write the record.** One row in the index, `open_moves`, committed before the move is sent. If that takes over 500 ms (S): `503 unavailable`, and no byte is sent. If a row exists already, it is kept and nothing is written.
3. Check again that the press still lives and the session is the same. The user may have let go meanwhile.
4. Send the move, once. As soon as step 1 is passed the view counts as turning (section 6).

Whatever the camera answers, a refusal or nothing included: **every move of which a byte was written gets a stop.** A refusal ends the press at once; silence does not, because the camera may be turning.

**A press that has ended never comes back.** The service remembers ended ids for 60 s, 64 per camera (S), also of a stop that arrived **before** its move. A renewal of an ended or unknown press is `409 press_ended`, also after a restart of the service. A first
request that is delayed for longer than that could still start a move; nobody renews it, so it lasts 1.5 s.

**Who steers**

- While a press is open, a move of another login is refused with `409 in_use`. So are going to a position, going home and starting a patrol.
- A new press of the **same** login replaces the old one: stop, its answer or the proof, then the new move; with neither after 3 s it is not sent (`no_answer`). The same login is one session or one API key, so two phones with one account are two.
- **A stop is accepted from everybody who may control the camera.** It is never refused because somebody else steers, nor with `429`. Several stops at the same time become one. The other page then says that somebody stopped the camera.
- A stop that nobody's move needs (tracking or another app turns the camera) is sent as well: a person asked for it. What it does to a patrol or to tracking is not known (Q26). **The driver by itself** sends `stop` only for an open move of ours.
- Going to a position and going home end by themselves: no lease, no record. A stop is accepted meanwhile; that it ends such a move is an assumption, Q12 covers only moves. If a new move comes first, a stop goes before it.
- **A patrol runs until somebody stops it.** That is its purpose, so neither a closed page nor a stop of the service ends it. While a patrol is known to run, a move is refused with `409 patrol_running`, and the page offers to stop it with `stopPatrol`.

### Confirming the stop

A status 200 does not prove that the camera stands (note 7.10).

| step | |
|---|---|
| no answer | again after 1 s, 3 stops in all. If **no whole frame at all** has come since the first, the connection counts as dead 1 s after the third, and ends. If frames come, the camera lives and only keeps quiet about stops: go on with the reads |
| answer, or 3 stops without one | wait for the proof. **Proof is** 542 with `ptzRunning` 0 that arrived **after the answer**, or two reads of 433 with the same position, at least 2 s apart, both asked for after the answer. Without an answer only the two reads count, both asked for at least 1 s after the last stop |
| it still moves: 542 says 1, or the reads differ | stop again, 3 answered stops in all, 2 s apart; then the result is **not confirmed**. Without this limit a patrol, tracking or another app would keep us sending |
| one read has no answer | read again. That is not "cannot be read". After 10 s without a proof the result is not confirmed (S) |
| the camera refuses 433 with a status **and** has never pushed a 542 (kept in the index beside `turns`, section 6) | it cannot tell. Not confirmed; the record stays until the first stop after the next login. If that one is answered with 200 and there is still no push or read, the record goes, and the log says that the stop was never confirmed. This is the only case in which a 200 is enough |
| it refuses 433 but is known to push 542 | only the push counts. If none comes, for example because the camera already stood at the login, the record stays until the push at the end of a later move |

- With proof the record is deleted. A failed delete is tried again; a row too many costs one harmless stop.
- **After "not confirmed" no more stops are sent** until a person presses Stop, or after the next login. The reads of section 6 go on. As soon as they show that the camera stands, the record and the notice go.
- A zoom would be checked with 294, not 433. We start none that needs a stop (section 1).
- A new move may start once the last stop was answered or the camera is proved to stand; it need not wait for the proof. The one record covers both.

### What stops the camera

"After" is the time until the stop is **written**. How long the camera itself needs to react is not known; #956 measures it. "+ 1 s" is a write that is under way.

| event | what stops the camera | after, at most |
|---|---|---|
| button released; pointer leaves it; touch cancelled; window loses focus; page hidden; view closed | the stop request of the page. If it is lost: the lease | at once + 1 s; else 1.5 s after the last renewal + 1 s |
| page or browser closed, or crashed; phone locked | the page tries to send a stop; if it cannot: the lease | 2.5 s after the last renewal |
| browser offline | the lease. Renewals that arrive late do not start it again | 2.5 s after the last renewal |
| button held too long, or a page that renews for ever | the longest press | 30 s + 1 s |
| somebody else presses Stop | the stop | at once + 1 s |
| the right, the login or the key is taken away | no renewal is accepted, so the lease | 2.5 s after the last accepted one |
| the index hangs, so nobody can be checked | renewals fail too, so the lease | 2.5 s |
| another request waits for its answer | the stop; it does not wait for answers | at once + 1 s |
| the intake of events is full | the stop; the task writes although it does not read | at once + 1 s |
| the camera gives no answer, the connection seems to be up | 3 stops; after 3 s in silence the connection ends, then as the next row | 3 s + the next row |
| **session lost** | **nothing of ours can.** The camera turns on until its limit (assumption, Q14). `stop` is the first message after the next accepted login, before the subscription | the next login. The first try comes after about 2 s, later ones after up to 30 s; 15 minutes or more when the login limits hold it back; **no limit** while the camera cannot be reached |
| clean stop of the service | the task, first of all, for all cameras at once. No new move is accepted. It waits 2 s for the answer (S), then logs out. Without proof the record stays | 1 s. `close` takes at most 5 s then, 2 s without an open move; the deadline is 10 s |
| **crash, kill, power cut of the host** | nobody until the next start. Then the record: `stop` is the first message after the login | start + the next login. If the service is not started again: the limit of the camera |
| restart | the two rows before; a press never goes on over a restart | |
| the login is refused meanwhile | nothing of ours; the record stays | until the credential is right again |
| the camera itself restarts | the restart (assumption: no source says so); then `stop` after the login all the same | |

- **A camera that can turn in a full circle has no limit on that axis.** If the connection is lost, it may turn until the next login. This is risk 1. It is the reason for the longest press, the record and Q14.
- A move is **never** sent again after a lost session. The press has ended, and its next renewal gets `camera_offline` or `press_ended`.
- **The record:** `open_moves(camera_id PRIMARY KEY, started_at_ms)`, `ON DELETE CASCADE` with the camera. The index is written with `synchronous = FULL`, so the row survives a power cut. A file beside the index was turned down: a second store with its own locking and
  rollback. A record that comes back with an old snapshot costs one stop.
- In staging a record of a camera that is not lent is left alone: no stop is sent.

### What a user sees

`GET .../controls` has the state `turning`, `stopping`, `standing` or `unknown`, and `stop`: `none`, `confirmed` or `not_confirmed` with a cause. It is answered from memory. The page asks every second while the panel is open (S).

| cause | sentence on the page |
|---|---|
| `no_connection` | "There is no connection to the camera. It may still be turning. Wardenlens stops it as soon as the camera answers." |
| `still_moving` | "The camera got the stop but still turns. It may be following something, be on a patrol, or be steered by another app. Look at the picture." |
| `no_answer` | "The camera did not answer. Nobody knows whether it has stopped. Look at the picture." |
| `cannot_tell` | "This camera does not tell whether it stands. Look at the picture." |

- The notice is on the live view of the camera for everybody who may control it, with a button "Stop again". It survives a reload and a restart, because it comes from the record. It goes only as said above.
- The page also repeats a stop request that the **service** does not answer, each second, 5 times (S), and then says: "Wardenlens does not answer. The camera stops by itself within a few seconds if its connection works."
- Each "not confirmed" is one warning in the log, with the camera id and the cause.

## 4. Rights

**One right, `control_cameras`, for all cameras** (ruling O2). Admins always have it. A right per camera was turned down by that ruling.

| control | who | an API key needs |
|---|---|---|
| see what the camera offers, its state, and whether one may control it | every user; names of positions only who may control | `control_cameras` or `manage_cameras` |
| turn, stop, go to a position, go home, start and stop a patrol, zoom and focus | **the right** | `control_cameras` |
| white light for a while, siren | **the right** | `control_cameras` |
| talk | **the right**, over HTTPS | never |
| save or overwrite a position; save home here; return to home on, off and after how long; tracking; infrared; light mode | admin | `manage_cameras` |
| set the normal view (section 6) | admin | `manage_cameras` |
| network services | admin, ADR 0012 section 9 | `manage_cameras` |
| give or take the right | admin's session with a fresh check | never |

**Route table (amends ADR 0009 6.2).** One more value of `access`: **`Control`** = role `admin`, or a user with the right, now. CSRF is `Always` on every write; the socket for talk needs `Origin`. Until #978 the routes of the second and third row are `Admin`. The session answer
(ADR 0009 6.4) gets `user.control_cameras`, the effective right, so the page knows what to show. The page only hides; the API refuses.

**Users (amends ADR 0020 sections 4 and 11).** `users` + `control_cameras INTEGER NOT NULL DEFAULT 0 CHECK (control_cameras IN (0,1))`. Nobody gets it by the update. `PATCH /users/{id}` takes exactly one of `role`, `disabled`, `control_cameras`. Giving and taking both need the fresh
check, and are checked again in their own transaction. It ends no login. An admin who is demoted keeps only what the column says. Command line: `user control <name> on|off`, and `user list` shows it.

**How fast it is gone:** the next request is refused, so a press ends with its lease. An open talk ends within about 2 s by the wake-up of ADR 0020 section 2, at the latest with the check every 30 s.

**API keys (amends ADR 0020 sections 6 and 11).** Permission `control_cameras`, **bit 32**, so `permissions BETWEEN 1 AND 63`. Everybody who has the right can choose it for a key. `manage_cameras` does not include it, and existing keys do not get it. `token create --role` keeps its two
sets, so no key of the host can move a camera. As for every key, the right of the owner counts at each request. If #882 is merged first, #977 adds the bit.

**Log of changes (amends ADR 0020 section 9).** "Right given" is an action that gives access; "right taken" is one of the others, merged per target. So each target has 5 merged rows instead of 4: 100 + 100 + 6 + 5 x 163 = **1021** rows per user and day, with ADR 0021 **1043**. A full log
still lasts over 9 days.

## 5. Settings and log

**Two ways to change a camera (amends ADR 0012 section 9).**

| way | what |
|---|---|
| **direct:** one press by an admin (ruling O1) | tracking and its method; home position (save here, return on or off, time); infrared; light mode; saved positions (save, overwrite) |
| **ADR 0012 section 9:** propose, approve, apply, revert | network services, and every other lasting setting until an ADR says otherwise |

The direct list is fixed in core. A test puts every request that can be built into exactly one of: read, momentary, direct, section 9. `cameras.allow_changes` guards section 9 only; for the direct list the press is enough, as the owner ruled. There is no revert: the old value is in the log and can be
set again. **A position that was overwritten cannot be brought back**, so the page asks first.

**A direct change**

1. One at a time per camera; the next one is `camera_busy`.
2. Read. If the value is already the wanted one, answer with success and write nothing.
3. Change one element, keep all others, add none that the camera did not send, and write once. Message 331 is built anew with the values just read; only "save home here" has `needSetPos` 1.
4. Read back, whatever the answer was, up to 3 times 2 s apart (S). The wanted value: done. Another value: `camera_refused`. No readable answer: `no_answer`. The page then shows "not known", never the value that was clicked.

- **What else can change:** a setting that somebody changes in the Reolink app between step 2 and 3 is overwritten if it is in the same document. That is the time of one answer (risk 7).
- "Go home" may also write the settings that are sent with it (Q25), so it sends those just read.
- **Return time:** the page offers 60 s and the value that the camera holds now, until Q17 is settled.
- **A new saved position** takes the first listed place without a name, else the smallest free number from 1 to 64, from a list read just before (assumption, Q16). To overwrite, the number must be named. Names have 1 to 31 bytes without control characters, and are escaped.

**Staging (ADR 0012 section 11).** With `service.environment = "staging"` every control and every direct change, stop included, needs the camera in `cameras.lent`; else `403 changes_disabled` before a byte is sent. Until that key is built, staging refuses all. In production moves need no entry there.

**Log.** The service log, as for the mask (ADR 0017 section 8); not `auth_log`, whose bound is computed for changes of access.

| event | line |
|---|---|
| each accepted press, position, home, patrol, light, siren | user or key id, camera id, kind, direction or number, result |
| a stop that the page did not ask for | camera id and the cause: lease, longest press, other user, right gone, session lost, service stops, found at the start |
| a stop that is not confirmed | warning: camera id, cause |
| a direct change | user or key id, camera id, setting, **old and new value**, result. For a position: its number and the new pan and tilt; the old direction only if it is known |
| the normal view set | user or key id, camera id, whether the mask was deleted |
| talk | user id, camera id, start, end with cause, seconds |

Never logged: renewals, press ids, names of positions, any text of the camera, addresses, credentials, sound.

**Errors:** `409 camera_offline`, `409 in_use`, `409 press_ended`, `409 patrol_running`, `409 camera_busy`, `422 not_supported`, `404 no_such_position`, `502 camera_refused`, `504 no_answer`, `403 changes_disabled`, `403 forbidden`, `429`, `503 unavailable`. A body never holds a text of the camera.

## 6. The learned mask

**Rule.** An event is hidden only if the camera is **proved** to have shown its normal view in every picture that the verdict uses. Turning, elsewhere and unknown are the same for hiding and learning: nothing is hidden, nothing is learned.

| option | verdict |
|---|---|
| **one normal view per camera** | **chosen** |
| a mask per saved position | no: each needs days to learn |
| move the mask with the picture | no: needs a calibrated position and a model of the lens |
| find the turn from the picture alone | no: a slow turn looks like a cloud, and it says nothing about where the camera stands |

**Which cameras.** A camera turns if its catalogue entry says so (#949) **or** it has ever reported pan, tilt or a zoom by message 199; the report is kept in the index, so it also counts before the first login after a start. If the two disagree, it turns. All others behave as before.
A camera that turns but has no entry and no Baichuan session is not recognised: its filter must be switched off by hand (`docs/deploy.md`).

### Where the camera points

| view | when |
|---|---|
| **turning** | a move, a position, a home, a patrol or a zoom of ours was accepted and the camera is not yet proved to stand; 542 says 1; the last two reads differ |
| **normal view** | the last read is within the tolerance of the stored view, and nothing of the other rows holds |
| **elsewhere** | it stands, and the read is outside the tolerance |
| **unknown** | everything else: no read on this connection yet; session lost; a read failed or cannot be understood; 433 is not offered; a push 542 or 723 was dropped or unreadable; tracking can change the picture without turning (below); **no normal view set** |

- **Reading.** 433, and 294 if the camera has a zoom: after each login, after each move, on 723 and on 542 with 0. In between every 5 s, and **every second from the opening of a `motion` event until its judging is over, the first at once** (S). So a camera that pushes nothing is covered too (Q27).
- "Turning" ends after 60 s without another sign of movement (S) and becomes unknown, also when nothing can prove that the camera stands. So a lost 542, or a camera that cannot tell, does not switch our own detection off for ever.
- **Tolerance:** exactly equal until #956 has measured how much the position differs after returning home ten times (Q15). Then the largest difference seen, if the picture shifts by at most half a cell (5 of 320 pixels) at it. If it shifts more, the normal view cannot be used on that camera and it stays
  unknown. Where the numbers of a full circle wrap round, the camera reads as elsewhere: more events are shown.
- **Digital tracking** can enlarge the picture without moving a motor (note 7.15). Position and push say "normal" then, and the picture is another one. So while tracking is on and its method is anything but pan and tilt only (1), or cannot be read, the view is **unknown** (assumption; the note has no question for it
  yet, #956 should add one). Tracking is read after each login, each change of ours, each 60 s and with the first read of an event (S).

### Pictures come later than positions

A picture shows a moment before it arrived: camera, network and decoder take time. It counts as normal view only if all of this holds:

1. a read that was answered **at least 3 s before** the picture arrived said normal (S; #956 measures the delay);
2. a read that was asked for **after** it arrived says normal;
3. between the two there was no sign of movement, no command of ours that turns, no lost session and no failed or dropped message.

- The lease of the judge and `pending` go on as in ADR 0017 section 6; both are shown anyway. **Only `filtered` and the learning wait for the proof.** With a read at the opening the verdict comes one answer of the camera later than today.
- An event can close as `filtered` while its last second still waits for the proof. If the proof fails, the event becomes `none`; the engine keeps it for 30 s after the close, which is long enough.
- A picture without proof after 8 s counts as not normal (S; the ring of the analysis holds 10 s).

### What changes

| | in the normal view | else |
|---|---|---|
| rules R0 to R5 | as in ADR 0017 | doubt (one more case of R0): `none`. R1 and R2 may still say `real` |
| look-back of 3 s | complete as before | a picture without proof in it is doubt |
| after a turn, when the camera stands | | 3 s of delay, then a warm-up of 25 frames as after a gap (ADR 0017 section 3), because the background shows another view; then the look-back. So nothing is hidden in the first 11 s, also in the normal view |
| learning | as before | the running slot is thrown away; no slot trains; analysed time stands still, so nothing that was learned ages |
| areas drawn by hand, learned value | used | kept, not used |
| source at `max_open` | as before | latched as for every `none`, as without a filter |

**Events when the camera starts to turn, or its view becomes unknown**

| event | becomes |
|---|---|
| `pending`, open or kept for 30 s after its close | `none`: shown |
| `filtered` by a rule, open or kept | `none`: shown. Also one that had ended before the turn: a few more cards, no special case |
| `real` | stays |
| marked by an admin | stays: a person has looked at it |
| filtered and no longer kept by the engine | stays: every picture of it was judged with proof |
| open, and motion goes on during the turn and after it | one event; it can never be hidden again |
| it opens while turning, elsewhere or unknown | `none` |

Events of a camera on which tracking or the return to home moves the picture often are mostly shown. The page says so and names tracking as the cause.

### Setting the normal view

- An admin presses "Use the present view". The driver reads 433 twice, 2 s apart (and 294). Only if both are equal and nothing moves, the view is stored; else `409 turning` or `409 position_unknown`.
- **Another view deletes what was learned and the areas,** and gives a new `registration`, in one transaction, as "start over" with deleted areas (ADR 0017 section 12); the switches stay. An open page is `outdated`. The page asks first. The first view does the same: nobody knows for which view an older mask
  was learned.
- **The same view,** within the tolerance, keeps everything and does not move the stored position, so small steps do not add up.
- Stored beside the mask: `camera_views(camera_id, registration, turns, pushes_moves, pan, tilt, zoom, set_at_ms)`; position null = not set. `learn-again`, another host or path, and removing the camera delete the position too. An error when reading it means "not set".
- The page recommends the home position. "Save home here" does not change the normal view; if the camera then rests elsewhere, the page says that the normal view is not the home position.

**A mirrored or flipped picture** keeps its position, but the mask no longer fits. When Wardenlens changes it (#981), the same transaction deletes view and mask. When the Reolink app does, Wardenlens does not notice; that is risk 4, for fixed cameras too.

**States of the mask route (amends ADR 0017 section 8).** New, in this order, after `off` and before `too_large`: `turning`, `view_unknown`, `view_not_set`, `elsewhere`. `active` is never told in one of them. No notice of a new area, and no progress of the learning, is shown meanwhile.

**Until the normal view is built** (#951 to #967) every camera that turns is `view_unknown`, so all its events are shown.

### Our own motion detection (amends ADR 0019 section 3)

| situation | rule |
|---|---|
| **the camera turns** | no statement. An open event ends with `Lost` at once, as with lost video; no `Inactive`, no new `Active`. The state is `not_watching`, cause `turning`, with its time |
| **it stands again, wherever** | the same delay and warm-up as above, then movement starts an event as usual. From the end of the turn that is about 10 s (2 s of proof by reading, 3 s, 5 s). Somebody who walked in meanwhile starts an event if he still moves then; the page says "not watching" until then |
| **unknown** | detection goes on. A turn that nobody reports can then start an event, which is shown |

- `complete` of ADR 0019 section 4 is **not** sent when a turn is the reason for the `Lost`: such an event is never kept as `filtered`.
- Events that the camera reports itself are not touched, whether it turns or not. The recording goes on.

## 7. Abilities

After each subscription the session reads 199 (what the camera has), then 151 (what its account may do). If one fails, events go on and the part is "not known". 151 needs the plain user name: it goes out under the cipher of the session, and the buffer is wiped. At the levels `00` and `01`
somebody in the home network could read it there; that network is trusted (owner, 2026-12-22).

| for each feature | shown as |
|---|---|
| 199 has it, 151 allows it or does not say | offered, with ranges |
| 199 does not have it, or the element is missing | `camera_lacks_it` |
| 151 was read, and the ability that the note names for it is missing or read-only | `account_may_not` |
| section 1 says so | `not_supported`, with the reason |
| 199 could not be read | `not_known`: not offered |

- The note names abilities for 18, 19, 190, 208, 209, 294 and 295 only. For the others nobody knows which right is needed (Q13): they are offered, and a refusal is shown as `camera_refused`.
- The meaning of every bit in 199 comes from one source. A wrong bit costs a button that does nothing, or one that is missing.
- **More is asked where 199 is not enough:** a patrol if 64 lists one that is set up; zoom and focus if 294 has a range that is not empty or reversed; talk if 10 lists the known format; infrared if 208 has `state`, with the remark that the camera does not tell whether it has a lamp (Q24).
- Ranges, lists and names come from the camera: bounded, and names are shown as text only. Of a list that is too long the rest is cut and counted.

## 8. Its own detection as events

ADR 0007 section 7 has the mapping of message 33: `people`, `vehicle`, `dog_cat` become `person`, `vehicle`, `animal`, beside `motion`. From now on they are emitted (#975 answers #78).

- The last level is kept **per kind** and forgotten with the connection. A lost session ends each open kind as `source_lost`. A message that may have hidden an end ends the session, as for motion.
- **600 and 696** are used only if #956 sees them: `person`; `motor vehicle` and `non-motor vehicle` as `vehicle`; `animal`. `package` and all others are counted. A kind is active while **either** source says so, so both together give one event.
- `face`, `other` and `visitor` give no event; they are counted.
- **The filter judges only `motion`.** A person event is shown also when the motion of the same moment is hidden, and while the camera turns.
- The catalogue says `advertised` until a kind was really seen.

## 9. Talk

Blocked until Q19 (is the sound encrypted, is each message answered) and Q22 (the layout of a packet) are settled by the short test of ruling O3. Nothing is guessed. If the test shows that events stop arriving during a talk, this section is amended before the code.

| rule | value |
|---|---|
| way | browser, WebSocket route, service, the open event session (201, 202, 11) |
| microphone | the browser asks at the first press of Talk, never when a page loads. It is used only while the button is held, and released on letting go, hiding or closing |
| HTTPS | the route refuses a connection whose origin is not `https`, a page on the same machine included: `403 https_required` (ruling O3) |
| who | the right; only a session; `Origin` required. One talk per camera and one per user, the next gets `busy` |
| messages | binary, exactly 1280 bytes: 40 ms, 16 kHz, mono, 16 bits. Anything else closes the socket |
| speed | as played. At most 1 s waits; older sound is dropped. Nothing is buffered beyond that |
| end | letting go, 2 s without sound, 60 s (S), the right or login gone, clean stop. Then the sound that waits is played, at most 1 s, and 11 is sent |
| other messages | stops and keep-alives go between two packets; a packet is about 2 KB |
| somebody else talks (422) | `busy`. **We never send 11 to cut somebody off** |
| session lost in a talk of ours | 11 once after the next login, behind a stop |

- **Nothing is stored or logged** but user, camera and seconds. What the microphone of the camera itself picks up is not changed by this ADR.
- **Header (amends ADR 0010 section 5):** `Permissions-Policy: microphone=(self)` on every response. The content security policy stays as it is; the script for the sound thread is a file of our own.
- If Q19 shows that the sound goes in clear, everybody in the home network can hear the talk. `docs/deploy.md` says so.

## Assumptions

| question | we assume | if it is otherwise | settled by |
|---|---|---|---|
| Q12 spelling | small first letter works for moves and stop | the other spelling for all commands. If a camera takes a move and no stop, no moves on it | #956 |
| Q13 rights of the account | unknown ones are offered, a refusal is shown | `account_may_not` for more features | #956, reading part |
| Q14 connection lost | the camera turns on to its limit | it stops: risks 1 and 2 shrink, the rules stay. If #956 confirms that it turns on, the owner decides about ONVIF (owner action 2) | #956 for moves. The siren half stays open, so the siren keeps its count |
| Q15 position | equal numbers mean the same direction; unit unknown | tolerance; or no normal view on that camera | #956 |
| Q16 numbers of positions | section 5 | another rule for a new one | #956 |
| Q17 return time | only 60 s and the present value | more values | reading what the app sets |
| Q18 tracking and a move by hand | not known. The page says "Tracking is on, so the camera may turn again by itself" | the sentence | #956 |
| Q19, Q22 talk | nothing | section 9 | #985 |
| Q20 light mode | 289, and 438 if it is refused | one of them | #956 |
| Q23, Q25, Q26, Q31 | the careful way, as written above | siren "off"; less reading; the driver's stop after a login could become narrower; simpler light | needs a permission that O4 does not give |
| Q24 lamp | offered with a remark | `camera_lacks_it` | reading other cameras |
| Q27, Q30 pushes | they may be missing or unreadable, so we read as well | fewer reads | #956 |
| no question yet | digital tracking changes the picture of the sub stream, and a restarted camera stands | filter works during such tracking | #956; the researcher adds them to the note |

## Residual risks

1. **While the connection is down, nobody at our side can stop the camera.** It may turn to its limit, and a camera without a limit in a circle may turn until the next login: seconds if the camera answers at once, 15 minutes or more when the login limits hold it back, without end if it cannot be reached. Logging in faster was turned down: it can lock
   the account, and then nobody can stop it.
2. After a crash the same holds until the service is started again. If the **process hangs** without ending, its timers stand still too, and nothing notices. A watchdog is not part of this ADR.
3. A stop after a login can also end a patrol or tracking that somebody started meanwhile in the app (Q26).
4. **A picture that changes at the same position** is not noticed: mirrored or flipped in the app, the camera moved by hand, or a position that drifts after a power cut. Then the old mask can hide an event in another view. The way out is a start-over. Tracking that is switched on in the app is noticed within
   60 s, or with the next event.
5. A camera that leaves and returns between two reads, 1 s apart during an event, without a push: its pictures in between would count. The whole picture moves then, which is a wide change and so doubt in ADR 0017.
6. After a crash the white light may stay on, if the camera does not honour `duration` (Q31). The page shows it and can switch it off.
7. A setting changed in the app at the same moment can be overwritten.
8. After a crash during a talk the camera may say `busy` until it ends the old talk by itself.
9. Whoever has the right, or a cookie of such a user, can turn a camera away, sound the siren every 30 s and speak. Every use is logged with the user id; the right can be taken away at once. Recording goes on, but shows where the camera points.
10. On a camera that tracks often, little is learned and little is hidden.

## Consequences

- Easier: one session, one place that owns the connection and all its timers; cameras that turn can be filtered at all.
- Harder: the Baichuan session becomes a task with a queue; the verdict of a turning camera depends on two sources; each new request must be put into a list of section 5.
- Not done: rights per camera, a mask per position, deleting positions, changing patrols, `auto`, two lenses.

## Owner actions

1. **Does one press of an admin also cover the status light, the brightness of the white light and the autofocus?** Ruling O1 does not name them. Until the answer they are shown and not changed. Recommended: yes. Nothing waits for it.
2. Only if #956 shows that a camera turns on after a lost connection: accept risk 1, or allow ONVIF on that camera as a second way to stop. ONVIF is one more login surface.

## Downstream tasks

| ticket | sections | change to the ticket |
|---|---|---|
| #949 | 6 | none |
| #950 | 6 | one state is enough at first; the four names of section 6 come with #967. R1 and R2 may still say `real` |
| #951, #952 | 6 | the state is `view_unknown` |
| #953, #954 | 1, 7 | a list of all ids that can be built. The note has a message to delete a position (one source); we do not send it |
| #955 | 3 | `renew` in the input; ended and unknown presses; same login replaces; the limited repeats; `patrol_running` comes with #969 |
| #956 | Assumptions | + digital tracking and the sub stream; + delay between position and picture; + time from `stop` to rest; + does `stop` end a move to a position |
| #957 | 2, 7 | the task that owns the connection is built here; 8 requests under way |
| #958 | 2, 3 | + the record `open_moves` (a step in the index), and **confirming** the stop. `stop` goes out after the login and **before** the subscription, not after it. Three stops without an answer end the connection only if no frame came |
| #959, #960 | 3, 4, 5 | + `renew`, `press_ended`, `camera_busy`, `changes_disabled`; `GET .../controls` has the state of the stop |
| #961 | 3 | the four sentences of "What a user sees" |
| #962 to #964 | 1, 3, 5 | the app is needed to delete a position because we do not send the message, not because there is none |
| #965 | 6 | the cadence of the reads; tracking method; pushes that were dropped |
| #966, #967, #968 | 6 | `camera_views` with `turns` and `pushes_moves` (#958 reads the second); tolerance 0 until measured; the proof before and after a picture |
| #969 to #971 | 1, 3, 5 | `patrol_running` |
| #972 to #974 | 1 | **no siren "off"**: no sequence, no route, no stop button. Status light and brightness wait for owner action 1 |
| #975, #976 | 8 | none |
| #977 to #979 | 4 | the log of changes and its bound; `user control` |
| #980 | 6 | no `complete` for a turn |
| #981 | 1 | amends the table of section 1 |
| #982 to #984 | 1, 7 | autofocus waits for owner action 1 |
| #985 to #988 | 9 | **HTTPS also on the same machine**; API keys cannot talk |
| #989 | all | |
| #882, #886 | 4 | bit 32 and the CHECK up to 63; two more actions |
