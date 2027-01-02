# Reolink HTTP API protocol note (cameras that turn)

Status: reviewed   Ticket: #946 (epic #945)   Last updated: 2027-01-02

Audience: whoever decides whether a driver for this API is needed. The comparison of the protocols and the
recommendation are in `baichuan.md` 7.21: **Baichuan for everything it offers; this API only for what it lacks.**

## 1. Provenance

- **Owner ruling (2026-12-20, recorded on #316; it covers all camera driver protocols):** facts may be learnt from any public material; no
  code is copied. This note is prose and tables written for it. The only names taken over are wire identifiers.
- No site data: no host, serial, credential or capture. No camera was contacted.
- **Implementer rule:** work from this note, the driver doc and the ADRs. Open no source.

### Confidence scale

| label | meaning |
|---|---|
| **2S** | Reolink's guide [RG8] and reolink_aio [AIO2] agree. They are **not independent**: an author of a client has very likely read the guide. They do not share a code lineage, and the client is used against real cameras. Both places are named |
| **1S** | one source, named |
| **INF** | inferred; from what is said |

The guide is from April 2023 and is known to lack newer commands. Its examples contain typing errors. Where a field is only in [AIO2] it is marked 1S.

## 2. Transport, login and tokens

### 2.1 Requests

| fact | confidence | citation |
|---|---|---|
| `POST /cgi-bin/api.cgi?cmd=<command>&token=<token>`, JSON body, over HTTP or HTTPS. Only POST. | 2S | [RG8] 2.1; [AIO2] `send_chunk` |
| The body is an **array** of commands, each with `cmd`, `action` and `param`. `action` 0 asks for the value, 1 also for `initial` and `range`. | 2S | [RG8] 2.2, 2.5; [AIO2] `api.py` `get_host_data` |
| The answer is an array with `cmd`, `code` (0 = success) and either `value` or `error` (section 8). A write answers with `value.rspCode` 200. | 2S | [RG8] 2.2; [AIO2] `send_setting` |
| More than about 35 commands in one array fail with -16. | 1S | [AIO2] `send`, `MAX_CHUNK_ITEMS` |
| JSON sometimes comes with the content type `text/html`. | 1S | [AIO2] `send_chunk` |
| HTTP is off by default. For HTTPS and the others see `baichuan.md` 7.19. | 1S (Reolink) | [RG8] 2.1 |
| Ports 80 and 443. | 2S | [RG8] 3.3.17; [AIO2] `_login_try_ports` |
| Some cameras have no HTTP API at all (`baichuan.md` 7.9, `netPort`). | 1S | [AIO2] `baichuan.py` `get_abilities` |

### 2.2 Login

**Rule for a driver (INF, from the facts below; ADR 0012 section 6, ADR 0016).** Use this API **only over HTTPS with the camera's certificate pinned**: an
explicit enrolment, then a comparison with the pin and a check of the handshake signature. Verification is never switched off. **There is no fallback to HTTP:** if HTTPS is
off, refused or shows another certificate, the driver sends no login and reports it. The reason: the password goes out as it is. Whether these cameras
speak TLS 1.3, which the ADRs ask for, is Q7.

| fact | confidence | citation |
|---|---|---|
| Command `Login`, `param.User` with `userName` and `password`, each 1 to 31 characters. **The password is sent as it is**, in the body. | 2S | [RG8] 3.2.1; [AIO2] `login` |
| `Version` 0 or absent: no private encryption. 1 is a private method that Reolink does not publish. | 1S | [RG8] 3.2.1 |
| The answer has `Token.name` (under 32 characters) and `Token.leaseTime` in seconds, normally **3600**. | 2S | [RG8] 2.3, 3.2.1; [AIO2] `login` |
| The token goes into the URL of every later request, so it reaches access logs and proxies. Redact the query string. | 2S; advice INF | [RG8] 2.3; [AIO2] `send_chunk` |
| Renewal is a new login. reolink_aio logs in again 300 s before the end. | 1S | [AIO2] `login` |
| `Logout` with the token releases it. | 2S | [RG8] 3.2.2; [AIO2] `_logout_http` |
| **Do not send `Logout` without a token:** on some firmware every later token is then refused with -6. | 1S | [AIO2] `_logout_http` |
| A change of the network ports makes the tokens invalid. | 1S | [AIO2] `set_net_port` |
| Special characters in a password can make trouble; Home Assistant allows only letters, digits and a short list. | 1S | [HA-D] |
| The camera's certificate is not checked by reolink_aio. So HTTPS there protects against listening but not against a false camera, which would get the password in clear. | 1S; consequence INF | [AIO2] `SSL_CONTEXT`. Not to be copied: see the rule above |

A `Digest` login is hinted at by the error codes -46, -47 and -301, but the guide does not describe it: Q2.

### 2.3 Number of sessions

There is a limit: -5 "max session" and -507 (-5 2S: [RG8] 4.1; [AIO2] comment in `login`. -507 1S [RG8] 4.1). **The number is not documented** (Q1). A client that crashed
keeps its session until the lease ends, up to an hour (1S [AIO2] `login`, `_logout_http`). So: one token per camera, kept and shared, released on shutdown (INF).
`GetOnline` lists the sessions (`userName`, `ip`, `level`, `sessionId`, `canbeDisconn`); `Disconnect` ends one (1S [RG8] 3.2.7, 3.2.8).

### 2.4 Lock-out

| fact | confidence | citation |
|---|---|---|
| `GetSysCfg` reports `loginLock` (on or off), `allowedTimes` (5 in the example) and `LockTime` (300 s). Only `loginLock` can be changed. In the example the initial value is off. | 1S | [RG8] 3.2.9, 3.2.10 |
| Reolink's help page: about 10 wrong passwords within 3 minutes lock the account for 5 minutes. This disagrees with the 5 above. | 1S, search excerpt only | [RL-7] |
| -105 "Frequent logins, please try again later" exists. How long it lasts is not documented. | 1S | [RG8] 4.1 |
| Also "Login has been locked" as text, and -506. | 1S | [AIO2] `send_chunk`; [RG8] 4.1 |

Advice (INF): one wrong password stops the driver until the credential changes, as ADR 0012 5.1 has it for Baichuan. That
includes "login denied" (-503): a refused credential sent again feeds the lock-out counter. Whether the two
protocols share the counter is not known (Q3).

## 3. Abilities: `GetAbility`

### 3.1 Form

`param.User.userName` is the account; empty means the present one. The answer has `value.Ability` with device entries and the array `abilityChn`, one object
per channel. Each entry has `ver` (0 = not supported, otherwise a version or a kind) and `permit` (2S: [RG8] 3.1.1; [AIO2] `api_version`).

`permit` bits: 1 option (execute), 2 write, 4 read; 7 is everything (1S [RG8] 3.1.1, the table; the prose next to it is unclear). So this one
request tells what the camera has **and** what the account may do. An entry with `permit` 0 and `ver` above 0 should be shown as not allowed (INF).

### 3.2 Entries

| feature | entry (in `abilityChn` unless noted) | values | confidence | citation |
|---|---|---|---|---|
| PTZ | `ptzType` | 0 none **or no permission**; 1 zoom and focus only; 2 pan, tilt, zoom; 3 pan, tilt; 4 "simulated ball machine"; 5 as 2 without speed. 6 and 7 are newer: 6 pan and tilt, 7 pan only | 0 to 5: 2S; 6, 7: 1S [AIO2] | [RG8] 3.1.1; [AIO2] `construct_capabilities` |
| zoom control | `ptzCtrl` | 0; 1 zoom; 2 zoom and focus with a slider | 1S [RG8] | [RG8] 3.1.1 |
| directions | `ptzDirection` | 0 eight directions and automatic turning; 1 four, no automatic | 1S [RG8] | [RG8] 3.1.1 |
| positions, patrol | `ptzPreset`, `ptzPatrol` | 0 or 1 | 2S; `ptzPatrol` 1S [RG8] | [RG8] 3.1.1; `ptzPreset` also [AIO2] `construct_capabilities` |
| speed | `supportPtzSpeed` | absent counts as yes, for `ptzType` 2 and 3 | 1S [AIO2] | [AIO2] `construct_capabilities` |
| calibration | `supportPtzCheck`, `supportPtzCalibration` | | 2S; second 1S [AIO2] | [RG8] 3.1.1; [AIO2] `construct_capabilities` |
| rectangle | `supportPtz3DLocation` | | 1S [AIO2] | [AIO2] `construct_capabilities` |
| autofocus | `disableAutoFocus` | 1 = can be switched | 2S | [RG8] 3.1.1; [AIO2] `construct_capabilities` |
| digital zoom | `supportDigitalZoom` | | 1S [AIO2] | [AIO2] `construct_capabilities` |
| guard | no entry; reolink_aio tries `GetPtzGuard` and looks whether it answers | | 1S [AIO2] | [AIO2] `construct_capabilities`, `get_host_data` |
| tracking | `aiTrack`, `aiTrackDogCat`; `supportAITrackLimit` | | `aiTrack` 2S; the others 1S | `aiTrack` [RG8] 3.1.1 and [AIO2] `construct_capabilities`; `aiTrackDogCat` [RG8]; the last [AIO2] |
| detection | `supportAi`, `supportAiPeople`, `supportAiVehicle`, `supportAiDogCat`, `supportAiFace` | | 1S [RG8]; reolink_aio uses `GetAiState` | [RG8] 3.1.1; [AIO2] `map_channel_json_response` |
| infrared | `ledControl` | | 2S | [RG8] 3.1.1; [AIO2] `construct_capabilities` |
| white light | `floodLight` (1 yes, 2 with automatic mode), `supportFLswitch`, `supportFLBrightness`, `supportFLSchedule` | | 2S for the first two | [RG8] 3.1.1; [AIO2] `construct_capabilities` |
| siren on alarm | `alarmAudio`, `supportAudioAlarm` | the guide has no entry for `AudioAlarmPlay` itself | 2S | [RG8] 3.1.1; [AIO2] `construct_capabilities` |
| talk | `talk` (device) | | 1S [RG8]. The API has no talk command; see `baichuan.md` 7.17 | [RG8] 3.1.1 |
| services | device: `supportHttpEnable`, `supportHttpsEnable`, `supportRtspEnable`, `supportOnvifEnable`, `supportRtmpEnable` | 1 = can be switched | 1S [RG8] | [RG8] 3.1.1 |

## 4. Movement

### 4.1 `PtzCtrl`

`param`: `channel`, `op`, optional `speed` and `id` (2S [RG8] 3.7.5; [AIO2] `set_ptz_command`).

| `op` | meaning | confidence | citation |
|---|---|---|---|
| `Left`, `Right`, `Up`, `Down`, `LeftUp`, `LeftDown`, `RightUp`, `RightDown`, `Stop`, `Auto` | as named | 2S | [RG8] 3.7.5; [AIO2] `enums.py` `PtzEnum` |
| `ZoomInc`, `ZoomDec` | zoom in, zoom out. The guide has the two texts the wrong way round; reolink_aio has `ZoomInc` as zoom in | 2S for the names, 1S for the direction [AIO2] | [RG8] 3.7.5; [AIO2] `enums.py` `PtzEnum` |
| `FocusInc`, `FocusDec`, `IrisInc`, `IrisDec` | | 1S [RG8] | [RG8] 3.7.5 |
| `ToPos` with `id` | go to a saved position | 2S | [RG8] 3.7.5; [AIO2] `set_ptz_command` |
| `StartPatrol`, `StopPatrol` with `id` | | 2S | [RG8] 3.7.5; [AIO2] `ctrl_ptz_patrol` |

- `speed`: the guide gives no range; its example is 32. Home Assistant offers 1 to 64 (1S [HA-C]). Leave it out if the camera does not report speed.
- **A move lasts until `Stop` or the mechanical limit** (1S [HA-D]). No source knows a time-out field (INF, from its absence in [RG8] 3.7.5 and [AIO2] `set_ptz_command`). Each request stands alone, so the camera
  cannot notice that the client has gone: it turns on, and with `Auto` without an end (INF). The rules of `baichuan.md` 7.10 apply here too: **no automatic repeat of a move, whatever the error** (section 8), and an expired token
  (-6) must not delay a `Stop`: check the lease before the move, not after it (INF).
- Is it moving? No command tells. `GetPtzCurPos` gives `Ppos` and `Tpos` (`param.PtzCurPos.channel`) (1S [AIO2] `get_state`, `ptz_pan_position`); the unit is not documented.

### 4.2 Zoom, focus, rectangle, calibration

| command | content | confidence | citation |
|---|---|---|---|
| `GetZoomFocus` | `zoom.pos`, `focus.pos`; with `action` 1 also the range | 2S; range 1S [AIO2] | [RG8] 3.7.12; [AIO2] `map_channel_json_response` |
| `StartZoomFocus` | `ZoomFocus` with `channel`, `op` `ZoomPos` or `FocusPos`, `pos` | 2S; `FocusPos` 1S [AIO2] | [RG8] 3.7.13; [AIO2] `set_zoom`, `set_focus` |
| `GetAutoFocus`, `SetAutoFocus` | `AutoFocus.disable`, 1 = off | 2S | [RG8] 3.7.10, 3.7.11; [AIO2] `set_autofocus` |
| `Get3DPos`, `Set3DPos` | `3DPos`: `posX`, `posY`, `posWidth`, `posHeight`, `speed` 1 to 64, `width`, `height` | 1S [AIO2] | [AIO2] `set_ptz_3d_zoom`, `ptz_3d_zoom_range` |
| `PtzCheck`, `GetPtzCheckState` | start the calibration; 0 idle, 1 running, 2 finished | 1S [RG8] 3.7.16, 3.7.17 (marked "NVR"); reolink_aio sends `PtzCheck` to cameras too | [RG8] 3.7.16, 3.7.17; [AIO2] `ptz_callibrate` |

### 4.3 Saved positions

- `GetPtzPreset` returns a list of `id`, `name`, `enable`. It holds **all** places, up to id 64, also the empty ones with `enable` 0 (2S: [RG8] 3.7.1; [AIO2] `map_channel_json_response`, which skips
  them).
- `SetPtzPreset`, `PtzPreset` with `channel`, `id` 1 to 64, `name` 1 to 31 characters, `enable`. 1 saves the present position, 0 removes it, and without
  `enable` only the name is changed (1S [RG8] 3.7.2; that 1 saves the *present* position is INF, the guide says only "on").

### 4.4 Patrol

- `GetPtzPatrol`: a list with `id` (1 to 6 in the example), `name`, `enable`, `running` and `preset`, a list of `id`, `dwellTime`, `speed` (1S [RG8] 3.7.3; `id`, `name`, `enable` 2S with [AIO2] `map_channel_json_response`).
- `SetPtzPatrol` writes one of them, with at most 16 positions (1S [RG8] 3.7.4). The unit of `dwellTime` is not given; seconds is likely (INF).

### 4.5 Home position ("guard")

| field | meaning | confidence | citation |
|---|---|---|---|
| `benable` | return by itself | 2S | [RG8] 3.7.14; [AIO2] `set_ptz_guard` |
| `bexistPos` | a guard position exists | 2S | [RG8] 3.7.14; [AIO2] `ptz_guard_enabled` |
| `timeout` | seconds. "Can only be 60 second now" [RG8]; Home Assistant offers 10 to 300 [HA-C] | 1S each, they disagree | [RG8] 3.7.15; [HA-C] `number.py` |
| `cmdStr` | write only: `setPos` or `toPos` (go there now) | 2S | [RG8] 3.7.15; [AIO2] `set_ptz_guard` |
| `bSaveCurrentPos` | write only: 1 = the present position becomes the guard | 2S | [RG8] 3.7.15; [AIO2] `set_ptz_guard` |

Commands `GetPtzGuard`, `SetPtzGuard` ([RG8] 3.7.14, 3.7.15). To change only the time, send `setPos` **without** `bSaveCurrentPos` (1S [AIO2] `set_ptz_guard`).

## 5. Tracking and detection

- `GetAiCfg`, `SetAiCfg` (2S for the commands and `aiTrack`: [RG8] 3.11.1, 3.11.2; [AIO2] `set_auto_tracking`). `aiTrack` 0 or 1 on older firmware. If the answer has `bSmartTrack`, that is the switch, and `aiTrack` is the
  method: 2 digital, 3 digital first, 4 pan and tilt first (1S [AIO2] `set_auto_tracking`, `enums.py` `TrackMethodEnum`). `trackType` and `AiDetectType` have 0 or 1 for `people`, `vehicle`, `dog_cat`, `face`
  (1S [RG8] 3.11.1). `aiStopBackTime` and `aiDisappearBackTime`: delays (1S [AIO2] `set_auto_tracking`; the unit, seconds, is INF).
- `GetPtzTraceSection`, `SetPtzTraceSection`: `LimitLeft`, `LimitRight`, -1 = none (1S [AIO2] `set_auto_track_limit`; "none" is INF).
- `GetAiState`: per type `support` and `alarm_state` (2S: [RG8] 3.11.3; [AIO2] `map_channel_json_response`). It must be polled. `GetEvents`, newer, returns the same under `ai` together with `md` and
  `visitor` (1S [AIO2] `map_channel_json_response`).

## 6. Lights and siren

| command | content | confidence | citation |
|---|---|---|---|
| `GetIrLights`, `SetIrLights` | `IrLights` with `channel`, `state` `Auto`, `Off`, `On` | 2S; `On` 1S [RG8] | [RG8] 3.10.1, 3.10.2; [AIO2] `set_ir_lights` |
| `GetPowerLed`, `SetPowerLed` | status light, `state` `On`, `Off` | 2S | [RG8] 3.10.3, 3.10.4; [AIO2] `set_status_led` |
| `GetWhiteLed`, `SetWhiteLed` | `state` 0 or 1; `bright` 0 or 1 to 100; `mode`; `LightingSchedule` with `StartHour`, `StartMin`, `EndHour`, `EndMin`; `wlAiDetectType` per type | 2S; the last 1S [RG8] | [RG8] 3.10.5, 3.10.6; [AIO2] `set_whiteled` |
| `AudioAlarmPlay` | `channel`, `alarm_mode`, `times`, `manual_switch` 1 or 0 | 2S | [RG8] 3.8.12; [AIO2] `set_siren` |

- White light `mode`: **the sources disagree.** Guide: 0 always on at night, 1 on alarm, 2 at set times. reolink_aio: 0 off, 1 automatic, 2 on at night,
  3 schedule (1S each: [RG8] 3.10.5; [AIO2] `enums.py` `SpotlightModeEnum`). Q4.
- `alarm_mode`: `times`, or for a manual siren `manu` in the guide and `manul` in reolink_aio (1S each: [RG8] 3.8.12; [AIO2] `baichuan.py` `AudioAlarmPlay`). reolink_aio now sounds the siren only over Baichuan.
  A manual siren is not known to end by itself; use `times` with a small number and let it run out, as in `baichuan.md` 7.16 (INF).

## 7. Network services

`GetNetPort` and `SetNetPort`, `NetPort` with `httpEnable`, `httpPort`, `httpsEnable`, `httpsPort`, `mediaPort`, `onvifEnable`, `onvifPort`, `rtmpEnable`, `rtmpPort`,
`rtspEnable`, `rtspPort` (2S: [RG8] 3.3.17, 3.3.18; [AIO2] `set_net_port`). `SetNetPort` takes the whole object, `mediaPort` included, so a mistake can cut off Baichuan: another reason
to use message 36, which names one service (INF). To switch this API on, Baichuan is needed: `baichuan.md` 7.19.

## 8. Errors

`error.rspCode` is negative and `error.detail` is a text. Codes and texts: 1S [RG8] 4.1. Those that matter here:

| code | text | what a driver does (INF) |
|---|---|---|
| -1, -4, -23 | missing or wrong parameter | a fault of ours; do not repeat |
| -5, -507 | max session; login limit reached | wait; do not log in again in a loop |
| -6, -21 | please login first; token error | log in again once |
| -7, -27, -502, **-503** | login failed; invalid user; password error; **login denied** | refused: stop. No new login until the credential changes or an administrator asks (ADR 0012 5.1) |
| -105, -506 | frequent logins; login locked | stop. Wait at least 15 minutes, the interval ADR 0012 5.1 sets for logins without an answer (our choice, no source gives one) |
| -8, -10 | timeout; protocol | **a read**: repeat once. **A command that moves the camera or sounds the siren is never repeated**, because it may have been carried out; `Stop` may be. A setting: read it back. One bad command can fail a whole array (1S [AIO2] `send_chunk`), so send it alone |
| -9 | not supported | treat the feature as absent |
| -12, -13 | get or set config failed | report |
| -16, -17 | send, receive failed | see 2.1, too many commands |
| -26 | ability error | probably no permission (INF from the name; Q5) |
| -99 | device offline | recorders only |

## 9. Open questions

- Q1: How many sessions does a camera allow? Read only: `GetOnline` while the app and a recorder are connected; the limit itself is not shown.
- Q2: Is there a login that does not send the password? Read only: an unauthenticated `Login` request without a user, to see what the answer offers.
  It may count as a failed attempt, so the owner decides.
- Q3: Do Baichuan and HTTP share the lock-out counter, and what are `loginLock`, `allowedTimes`, `LockTime` on present firmware? Read only for the second part: `GetSysCfg`.
- Q4: What do the values of the white light `mode` mean? Read only: `GetWhiteLed` after each choice the owner makes in the app.
- Q5: What does `GetAbility` return for a plain user, in `ptzType` and `permit`? Read only: `GetAbility` with such an account.
- Q6: Unit and range of `Ppos` and `Tpos`. Read only: `GetPtzCurPos`, as `baichuan.md` Q15.
- Q7: Which TLS versions does the camera's HTTPS server speak, and does its certificate stay the same after a restart and an update? Read only: a handshake
  without a login, at two times. A pin is useless if the certificate changes by itself.

## Sources

Read on 2027-01-01 and 2027-01-02 in a scratch directory outside the repository; nothing was executed.

| key | source | licence | how used |
|---|---|---|---|
| [RG8] | Reolink, "Camera HTTP API User Guide", version 8, 2023-4, PDF, 361 pages. Copy at https://github.com/mnpg/Reolink_api_documentations (commit 21e6b68e9ef57c9f90da316a5551aa758f882165, `official/`); Reolink's own download link (https://community.reolink.com/topic/4196/) leads to a folder that answers 404. Version 4 (2019-9) and the 2022 addendum on `PtzGuard` and `SysCfg` were compared | Reolink, all rights reserved (facts only) | sections 2 to 8 |
| [AIO2] | reolink_aio, `reolink_aio/{api,enums,exceptions}.py`, `reolink_aio/baichuan/baichuan.py` (a function without a file is in `api.py`), https://github.com/starkillerOG/reolink_aio (commit 2dcd81b46befa8d90462761ae64743acb8a2db03) | MIT | everything marked [AIO2] |
| [HA-C] | Home Assistant, `homeassistant/components/reolink/{services.yaml,number.py}`, https://github.com/home-assistant/core (commit 831a1e83a513fc44816cae7ac31de832a14efd2e) | Apache-2.0 | ranges. Built on reolink_aio, the same lineage |
| [HA-D] | Home Assistant documentation, "Reolink", https://www.home-assistant.io/integrations/reolink/ | CC BY-NC-SA 4.0 (facts only) | moves run until stop; password characters |
| [RL-7] | Reolink Support, "How to Set up Illegal Login Lockout", https://support.reolink.com/articles/15507097554841-How-to-Set-up-Illegal-Login-Lockout/ | Reolink, all rights reserved | search excerpt only, page not read |
