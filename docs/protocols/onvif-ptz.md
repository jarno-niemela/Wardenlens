# ONVIF PTZ and imaging protocol note

Status: reviewed   Ticket: #946 (epic #945)   Last updated: 2027-01-02

Covers the PTZ service and the parts of the imaging service for focus and infrared, and what is known of Reolink cameras. Discovery, the SOAP
envelope, login and events are not covered. Which protocol to use for which feature is in `baichuan.md` 7.21.

## 1. Provenance

- **Owner ruling (2026-12-20, recorded on #316; it covers all camera driver protocols):** facts may be learnt from any public material; no
  code is copied. The first source here is the ONVIF specification.
- No site data. No camera was contacted.

### Confidence scale

| label | meaning |
|---|---|
| **2S** | two sources agree. Used once below, for two separate user-side reports. Whether the client libraries behind them share a lineage was not checked, so no independence is claimed |
| **1S** | one source, named. A fact with [PTZ], [IMG] or [CORE] is what the specification **requires**. That a given camera does it is a different matter |
| **INF** | inferred; from what is said |

## 2. PTZ service

### 2.1 How a camera reports what it has

Namespace of the service: `http://www.onvif.org/ver20/ptz/wsdl` (1S [PTZ] 4, table of namespaces).

| request | gives | citation |
|---|---|---|
| `GetNodes`, `GetNode` | per node: token, name, `SupportedPTZSpaces` with a range each, `MaximumNumberOfPresets`, `HomeSupported`, `AuxiliaryCommands`, `MaximumNumberOfPresetTours` | 1S [PTZ] 5.1 |
| `GetConfigurations` | per configuration: the node, default spaces, default speed, **`DefaultPTZTimeout`**, optional pan, tilt and zoom limits | 1S [PTZ] 5.2 |
| `GetConfigurationOptions` | the spaces with ranges and the **range of time-outs** | 1S [PTZ] 5.2.4 |
| `GetServiceCapabilities` | `MoveStatus`, `StatusPosition`, `MoveAndTrack`, `EFlip`, `Reverse` | 1S [PTZ] 5.10 |

A kind of movement is offered if the node lists a space for it: absolute position, relative translation, continuous velocity; each for pan and tilt and for
zoom (1S [PTZ] 4, 5.1.1). **Do not take the velocity space for pan and tilt as proof that a camera turns:** 5.7.3.1 wants it in every node, while section 4 asks for a
space only if the node supports that movement. For a camera with zoom only the two do not agree, so it may report the space all the same. Check `ptzType` of message
199 (`baichuan.md` 7.9) as well (INF). Every move needs a **media profile token** whose profile contains a PTZ configuration; otherwise the fault is `NoPTZProfile` (1S [PTZ] 5.3).

### 2.2 Spaces

All under `http://www.onvif.org/ver10/tptz/` (1S [PTZ] 5.7, Annex A).

| space | range | meaning |
|---|---|---|
| `PanTiltSpaces/PositionGenericSpace` | -1 to 1 each | absolute; the whole range of the camera |
| `PanTiltSpaces/TranslationGenericSpace` | -1 to 1 each | relative; positive is right and up |
| `PanTiltSpaces/TranslationSpaceFov` | device specific | relative to the picture: what "click to centre" needs |
| `PanTiltSpaces/VelocityGenericSpace` | -1 to 1 each | continuous; positive is right and up. 5.7.3.1: **every** PTZ node shall have it; see 2.1 |
| `ZoomSpaces/PositionGenericSpace` | **0 to 1** | absolute; 0 is wide, 1 is tele. In every node with absolute zoom (5.7.1.3) |
| `ZoomSpaces/TranslationGenericSpace`, `ZoomSpaces/VelocityGenericSpace` | -1 to 1 | positive is towards tele |
| `PanTiltSpaces/GenericSpeedSpace`, `ZoomSpaces/ZoomGenericSpeedSpace` | 0 to 1 | speed for absolute and relative moves |

If a request names no space, the default of the configuration is used. Use the range the camera reports, not the one above (INF).

### 2.3 Moves and stop

| operation | rule | citation |
|---|---|---|
| all | they return at once and do not wait for the end. A new move replaces the old one | 1S [PTZ] 5.3 |
| `ContinuousMove` | mandatory. `Velocity` with optional pan-tilt and zoom parts; a part left out is not changed; **zero stops that axis**. Optional `Timeout` (an XML duration) | 1S [PTZ] 5.3.3 |
| **time-out** | the camera stops by itself after `Timeout`, or after `DefaultPTZTimeout` if none is given. Outside the accepted range: `TimeoutNotSupported` | 1S [PTZ] 5.2.1, 5.3.3 |
| `AbsoluteMove` | only with an absolute space. An unreachable position is a fault, `InvalidPosition` | 1S [PTZ] 5.3.1 |
| `RelativeMove` | only with a translation space. An unreachable target ends at the border | 1S [PTZ] 5.3.2 |
| `Stop` | mandatory. `PanTilt` and `Zoom` default to true, so an empty request stops everything | 1S [PTZ] 5.3.5 |
| `MoveAndStartTracking` | optional, `MoveAndTrack` | 1S [PTZ] 5.3.6 |

**If the connection drops while the camera moves:** each request stands alone, so the camera does not notice. By the specification it stops when the time-out
ends. This is the only one of the three protocols with a stop on the camera's side. Send a short `Timeout`, repeat the move while the button is held, and send `Stop` at the end
(INF). Do not rely on it before Q1 is answered.

### 2.4 Status

`GetStatus`: position (if `StatusPosition`), `MoveStatus` `IDLE`, `MOVING` or `UNKNOWN` (if `MoveStatus`), an error text and the time (1S [PTZ] 5.3.7). Some cameras of
other makes never return to `IDLE`, and some claim a space they do not serve (1S [FR]), so never wait for it without a limit (INF).

### 2.5 Saved positions, home, tours, auxiliary commands

| operation | rule | citation |
|---|---|---|
| `GetPresets` | `token`, optional name, optional position. The token is a text, not a number | 1S [PTZ] 5.4.2 |
| `SetPreset` | saves the present position; without a token a new one is made and its token returned. Faults: `MovingPTZ` while it moves, `TooManyPresets`, `PresetExist`, `InvalidPresetName` | 1S [PTZ] 5.4.1 |
| `GotoPreset`, `RemovePreset` | `NoToken` if it does not exist | 1S [PTZ] 5.4.3, 5.4.4 |
| `GotoHomePosition`, `SetHomePosition` | only if `HomeSupported`. Faults `NoHomePosition`, `CannotOverwriteHome` | 1S [PTZ] 5.5 |
| preset tours | `GetPresetTours`, `OperatePresetTour` with start, stop, pause; only if the maximum is above 0 | 1S [PTZ] 5.8 |
| `SendAuxiliaryCommand` | only a command from the list of the node, e.g. `tt:IRLamp\|On`, `tt:IRLamp\|Off`, `tt:IRLamp\|Auto` | 1S [PTZ] 5.6, [CORE] 8.7 |

ONVIF's home position is a place to go to on request. The automatic return of Reolink's guard (`baichuan.md` 7.14) has no counterpart in it (INF from 5.5).
Events `tns1:PTZController/PTZPresets/Invoked`, `Reached`, `Aborted` and `Left` tell about a move to a preset; they are recommended, not required (1S [PTZ] 5.11.1).

### 2.6 Login level

Reads are `READ_MEDIA`: administrator, operator and user. Moves, presets and imaging writes are `ACTUATE`: **administrator and operator only** in the default policy
(1S [CORE] 5.9.4, [PTZ]). `GetServiceCapabilities` needs no login. Reolink has only administrator and user; how these map is Q3.

## 3. Imaging service

Requests take a video source token, not a profile token.

| operation | rule | citation |
|---|---|---|
| `GetOptions` | the supported settings with their ranges | 1S [IMG] 5.1.4 |
| `GetImagingSettings`, `SetImagingSettings` | among others `Focus` with `AutoFocusMode` auto or manual, brightness, contrast, exposure, and **`IrCutFilter`**: on (day), off (night), auto | 1S [IMG] 5.1; the element name `AutoFocusMode` is INF (from the schema, not read). A mode "once after a move" may exist |
| `GetMoveOptions` | which of absolute, relative and continuous focus moves exist. Empty: no focus control | 1S [IMG] 5.3.2 |
| `Move` | moves the focus; **switches the autofocus off**. No time-out field for a continuous move | 1S [IMG] 5.3.1 |
| `Stop`, `GetStatus` | stop the focus; position and `MOVING`, `IDLE`, `UNKNOWN` | 1S [IMG] 5.3.3, 5.3.4 |

- After a manual focus the autofocus must be switched on again with `SetImagingSettings`, or the picture stays soft after the next turn (INF).
- `IrCutFilter` is the filter in front of the sensor, **not the infrared lamp**. The lamp is an auxiliary command (2.5). Many cameras switch both together (INF).
- There is nothing for a white light, a siren or the tracking setting in the two services (INF: none is named in [PTZ] or [IMG]).

## 4. Reolink cameras

| fact | confidence | citation |
|---|---|---|
| Port 8000. Off by default on some models and firmware; it can be switched on over port 9000. | see `baichuan.md` 7.4, 7.19 | |
| Basic moves over ONVIF work. | 2S | [FR]; [HA-P] |
| No Reolink PTZ camera offers `TranslationSpaceFov`, so "click to centre" is not possible over ONVIF. Baichuan message 445 does that. | 1S | [FR] |
| `GotoPreset` works on an E1 Pro with tokens such as `001`. On a second camera of the same model presets failed until the client read the list again. | 1S, one user | [HA-P] |
| Clients read the presets once; a position saved later in the app is missing until they read again. Read before use. | 1S; advice INF | [HA-P] |
| On an E1 Zoom zoom commands from one client had no effect, while another client and the app worked. No cause was found. | 1S, one user | [FR-D] |
| ZoneMinder's control script for Reolink stops with a timer of its own, about 1 s. That suggests the time-out of the camera was not relied on. | 1S, search excerpt only; the conclusion INF | [ZM] |
| Battery cameras have no ONVIF. | 1S | [AIO2] `baichuan.py` `get_host_data` (never reports it for them) |
| Home position, preset tours, `IRLamp`, imaging focus on Reolink: nothing found. | | Q2 |

## 5. Open questions

- Q1: Does a Reolink camera honour `Timeout`, and what are `DefaultPTZTimeout` and the accepted range? Read only for the second part: `GetConfigurations` and
  `GetConfigurationOptions`. The first needs a move.
- Q2: Which spaces, presets, home, tours and auxiliary commands does it report? Read only: `GetNodes`, `GetServiceCapabilities`; for imaging `GetOptions`, `GetMoveOptions`.
- Q3: May a Reolink account of level "user" send `ACTUATE` requests? Read only: `GetUsers` as administrator shows the level it maps to, but **not
  whether the camera enforces it**. That needs an `ACTUATE` request from such an account: a `Stop` while the camera stands still moves nothing.
- Q4: Are the preset tokens the numbers of Baichuan message 190? Read only: `GetPresets` and 190, compare.
- Q5: Does `GetStatus` give a position and a move state? Read only: `GetStatus` while the owner turns the camera with the app.

## Sources

Read on 2027-01-01, parts again on 2027-01-02, in a scratch directory outside the repository; nothing was executed.

| key | source | licence | how used |
|---|---|---|---|
| [PTZ] | ONVIF PTZ Service Specification, version 26.06, https://www.onvif.org/specs/srv/ptz/ONVIF-PTZ-Service-Spec.pdf | ONVIF, free to read and copy with its notice | section 2 |
| [IMG] | ONVIF Imaging Service Specification, version 22.06, https://www.onvif.org/specs/srv/img/ONVIF-Imaging-Service-Spec.pdf | as above | section 3 |
| [CORE] | ONVIF Core Specification, version 26.06, https://www.onvif.org/specs/core/ONVIF-Core-Specification.pdf | as above | access classes (5.9.4), auxiliary commands (8.7) |
| [FR] | Frigate documentation, "Autotracking", https://docs.frigate.video/configuration/autotracking/ | MIT project | Reolink lacks the field-of-view space; cameras that report wrongly |
| [FR-D] | Frigate discussion 17518, https://github.com/blakeblackshear/frigate/discussions/17518 (first part read) | user posts | one report |
| [HA-P] | Home Assistant forum, "Onvif Platform - PTZ / Preset on Reolink E1 Pro", https://community.home-assistant.io/t/onvif-platform-ptz-preset-on-reolink-e1-pro/550454 | user posts | one report |
| [ZM] | ZoneMinder forum, "ONVIF Control Script for Reolink Cameras With Authentication", https://forums.zoneminder.com/viewtopic.php?p=105229 | user posts | search excerpt only; the page answers 403 |
| [AIO2] | reolink_aio, `reolink_aio/baichuan/baichuan.py`, https://github.com/starkillerOG/reolink_aio (commit 2dcd81b46befa8d90462761ae64743acb8a2db03) | MIT | battery cameras |
