# 0021. Settings that can be changed in the web UI, and a maximum space for recordings

- Status: proposed
- Date: 2026-12-29
- Ticket: #888 (epic #887). The owner accepted the plan and its recommendations on 2026-12-29: one maximum per disk, not per camera.
- Amends: ADR 0005 sections 5, 6 and 9 (one table; the maximum in the planner; counting quarantined files), ADR 0004 sections 8 and 9 (a settings port in core; new routes), ADR 0013 section 7
  (`storage.hot_max_bytes` is allowed **with** an archive too, has other bounds and gets a sibling `storage.archive_max_bytes`; `hot_retention_secs` and the optional archive stay as written there)
- Builds on: ADR 0020 (#876, in review: fresh check, `auth_log`, session-only routes), ADR 0014 section 5 (mode ceiling), ADR 0019 section 6 (settings per camera)

0018 stays reserved, 0020 is in review. Code facts are from `origin/main` 44dd0270. Nothing was measured on the live system. Sources read on 2026-12-29: Docker, "Start containers automatically"; the manual pages `systemd.service` and `systemd.exec`.

## Context

**Today** `serve` reads one TOML file once, at start. A file that is not valid as a whole stops the start (exit 1). The storage thread copies the storage values into its own `StorageConfig` and ticks every 30 s
or when a recorder wakes it. It keeps a minimum free space per disk and moves video after 12 h, and it has no maximum. ADR 0013 decided `hot_max_bytes` for staging; it is not built.

**Reference site:** a main disk of about 900 GB that other files share, an archive of about 1.9 TB, five cameras, about 160 GB of video a day. That is about 22 MB per one-minute segment.

## Decision in short

| question | decision | section |
|---|---|---|
| What can be changed | 21 numbers from a pass-list in core; everything else stays in the file | 1 |
| Where | one row per setting in the index; saved over file over default | 2 |
| Bad saved value | the file value applies, with a warning; the service starts | 2 |
| Maximum | recordings in the index plus quarantined files, per disk, in bytes; `0` = none; at least 10 GB | 3 |
| Order | a floor and a maximum give one demand; oldest out first; the archive makes room before a move | 3 |
| Taking over | the storage thread reads the five storage values at the start of each tick | 4 |
| Preview | the planner itself, run on a copy of the rows; the save runs it again and compares | 5 |
| Restart | a normal stop; offered only where the operator has said that something starts it again | 6 |

## 1. Every key

**Rule.** Core has one table `SETTINGS` (key, range on the web, default, unit, when it applies, group). The overlay, the API, the command line and the page all use it. A second list, `FILE_ONLY`, names all other
keys. A test puts every key of `config/keys.rs` into exactly one of them, so a new key cannot become changeable by accident. The range on the web may be narrower than in the file, never wider.

"At once" = within about a minute, without a restart.

| key | file range (default) | web range | applies | what a bad value does |
|---|---|---|---|---|
| `storage.hot_max_bytes` **new** | 0, or 10^10 to 10^14 (0 = none) | same | at once | small: deletes or moves old video |
| `storage.archive_max_bytes` **new** | same | same | at once | small: deletes old video |
| `storage.hot_min_free_percent` | 0-90 (25) | 5-90 | at once | high: deletes video; low: fills a disk that others share |
| `storage.archive_min_free_percent` | 0-90 (25) | 1-90 | at once | high: deletes; 0: the disk fills, moves fail, and then the main disk deletes |
| `storage.hot_max_age` | 60-604800 (43200) | 3600-604800 | at once | low: the main disk is hardly used, so with a full archive less video is kept |
| `recording.segment_target_secs` | 10-290 (60) | same, and the check below | restart | short: more files than the storage loop can move; the disk fills |
| `auth.session_idle_secs` | ADR 0020 section 1 | 3600 to its maximum | restart | short: people log in all the time; long: a stolen cookie lives longer |
| `auth.session_absolute_secs` | ADR 0020 section 1 (0 = none) | 0, or 3600 to its maximum | restart | same |
| `api.event_ws_max_connections`, `api.event_ws_per_principal` | 1-64 (16), 1-16 (4) | same | restart | low: some pages get no live events |
| `api.max_downloads`, `api.max_downloads_per_principal` | 1-32 (8), 1-16 (4) | same | restart | low: downloads are refused |
| `api.max_transfer_secs` | 60-3600 (3600) | same | restart | low: long downloads are cut |
| `live.max_media_streams_per_connection` | 3-12 (12) | same | restart | low: fewer pictures at once |
| `clip.max_concurrent`, `clip.max_concurrent_per_principal` | 1-8 (4), 1-4 (2) | same | restart | low: clips are refused |
| `clip.max_span_secs`, `clip.max_bytes`, `clip.max_fragments` | 10-900 (300), 16 MiB-2 GiB (512 MiB), 1000-100000 (20000) | same | restart | low: long clips are refused |
| `recap.max_secs`, `recap.window_secs` | 5-120 (30), 60-3600 (600) | same | restart | short recaps |

| file only | why |
|---|---|
| `storage.hot_root`, `storage.archive_root`, `database.path`, `secrets.key_file`, `ui.assets_dir` | a wrong path loses recordings, the index or the page itself; a path from the web is an attack surface |
| `api.listen`, `api.allow_unspecified_bind`, `api.allow_cgnat_bind`, `api.trusted_proxies`, `live.local_networks` | open the service to more networks, or lock everybody out |
| `api.tls_cert_file`, `api.tls_key_file`, `api.allowed_origins`, `api.hsts_max_age_secs`, `auth.passkey_origin` (ADR 0020) | weaken or break the login; browsers remember HSTS for a year |
| `service.environment` | tells production from staging |
| `mode.max` | the ceiling is one of the "two deliberate acts" of ADR 0014; the mode itself has its own route |
| `storage.max_actions_per_tick` | 1 would delete two segments a minute while five cameras record five, so the disk fills. Nobody needs it on a page |
| `storage.hot_retention_secs` (ADR 0013), and every key not built yet (`analysis.*`, `remote.*`, `restream.*`, ...) | file only until a ticket decides otherwise |

**Segment length and cameras.** Each recorded segment costs two actions later: one move and one deletion. The web refuses (`too_short_for_cameras`) a length where
`2 x cameras x 60 / length > 1.5 x max_actions_per_tick` a minute (75 % of what the loop can do). With the default of 64 that is 6.25 s for five cameras (so 10 s is fine) and 20 s for 16. A camera added later can break the rule; `serve` warns at start.
Short segments also reach the row cap of 1,000,000 earlier: five cameras at 10 s write 43,200 rows a day, so 23 days. The page says so when the row cap comes before the space.

## 2. Saved values

| where | verdict |
|---|---|
| write the TOML file | rejected: mounted read-only in the container, loses comments, two writers |
| a second file in the state directory | rejected: an older version would ignore it, which is nice, but it needs its own locking, atomic writes and backup, and cannot share a transaction with the log and the check of the acting admin |
| **a table in the index** | **chosen** (accepted with the plan): one transaction, snapshot and backup included |

**Format.** `settings(key TEXT, value INTEGER)`; all changeable settings are whole numbers, so nothing is parsed and no text or secret can be stored. `0` means "none" where the table says so. Durations are seconds, space is bytes.

**Order: saved, then file, then default.** The overlay works on the parsed TOML table: the saved numbers are inserted and the **same** validation as for the file runs. So both have the same rules, and a default that
follows another key (such as "per person: 4, but at most the total") follows the saved one too.

1. Read the file and validate it **alone**, as today. A bad file still stops the start: it also names the index.
2. Open the index and read at most 200 rows.
3. Drop rows with a problem (table below), then validate the rest per group; at last validate the whole. If this last step fails (a bug), use the file alone and say so.

| problem | what applies | shown as |
|---|---|---|
| key not in `SETTINGS`: from a newer version, or put there by hand (such as `api.listen`) | the file; the row stays | `unknown` |
| value outside the web range, or a row that cannot be read | the file value of this key | `out_of_range`, `damaged` |
| valid alone, not together, for example after the file changed | the file values of the **whole group** | `conflict` |
| the table cannot be read | the file | one warning |

**Groups:** {both login lifetimes}; {the six limits for sockets, downloads and clips that share the sum of 128 or a "per person at most the total"}. All other settings stand alone; no storage value depends on another. A check that needs more than the
values, such as the camera count for the segment length, runs when saving and only warns at start. Since the file is valid alone and no rule crosses two groups, going back by whole groups always gives a valid result, in one step.

A dropped value is never deleted or repaired by the service. It is logged at start (key and problem) and shown on the page with "remove". When the cause is gone, it applies again.

**A file value can be stricter than the saved one,** so going back can delete video. If this happens because a value is **damaged while running**, the storage thread keeps the values it has. At a start the file value applies, as accepted by
the owner. This is residual risk 1. A later version must not narrow a storage range without a migration that adjusts saved values.

**Which one applies** is part of every answer: `source` is `saved`, `file` or `default`, with the file value and the default beside it. `serve` logs the keys with a saved value at start.

**Two admins at once.** Every answer carries `view`, "`<start id>-<revision>`". The start id is random per start, because the file values can change at a restart; the revision grows with every write to the table, by a trigger, so the
command line counts too. A change names the view it was made on; the transaction compares it: `409 settings_changed`. The page then shows both values and asks again. Nothing is merged.

**Command line,** on the host, also while `serve` runs or cannot start (one short transaction, no `wardenlens.lock`, as `user` in ADR 0020 section 4):

| command | does |
|---|---|
| `wardenlens settings show [--toml]` | all settings: applies, saved, file, default, problem. `--toml` prints the saved ones as lines for the file |
| `wardenlens settings clear <key>...` or `--all` | removes rows. For a storage value it prints saved and file value and that video may be deleted, and needs `--yes`. It cannot preview |

With compose: `docker compose run --rm wardenlens settings clear --all`; the entrypoint passes it on after checking the key file. Both need an index that opens. If it does not open, saved values are not the reason that the service does not start.
There is no `settings set`: on the host one edits the file. `config check` keeps reading the file only, because the entrypoint runs it before anything else; it says that saved settings are not included.

**Rollback to an older version.** The old program refuses a newer index (`SchemaTooNew`), so ADR 0013's rollback restores the snapshot from before the update. Then the saved settings of that moment apply, or, before #890, the file values. The
ticket's "ignores them safely" is true in this sense only. **Before a rollback past #890** run `settings show --toml` and put the lines into the file, without keys that the old version does not know: it refuses unknown keys. A rollback past #889 has no maximum and keeps
more video. ADR 0013's `state diff` must know the new tables.

## 3. Maximum space per disk

### What counts

| | counted? | why |
|---|---|---|
| segments in the index on this disk, by the index's `bytes` | **yes** | exact, and known at every tick without looking at the disk |
| quarantined files | **yes**, by allocated size | they are recordings, and without counting they could grow without limit |
| unfinished segments (`.part`) | no | at most one per camera: about 110 MB at the reference site at 60 s, about 540 MB at 290 s, never above 1 GiB per camera. Shown in the help text |
| the copy that a move is writing | reserved before the move | so the archive is never over, not even for a moment |
| files without a row, a main-disk copy left after a move | no | rare; the walk at start adopts, removes or quarantines them; reported today |
| index, vault, other files; metadata of the file system | no | not recordings; under 0.1 % |

**Counting the quarantine.** The loop lists it at start, every 20th tick (10 minutes) and after deleting from it. Between listings, each newly quarantined file adds its size. With more than 100,000 files the number is a lower bound and
`quarantine_incomplete` is set, as today. The planner gets it per disk as an input and subtracts it from the maximum.

**Unit.** `1 GB = 1,000,000,000 bytes`, `1 TB = 1000 GB`, as on the label of a disk. The page says so once, because other tools show GiB (500 GB = 465.7 GiB). File, table and API hold bytes.

**Smallest value: 10 GB** (ADR 0013 said 1 GiB). It is more than nine times the largest possible segment (1 GiB), so rounding to whole segments cannot empty a disk. Its 1 % of headroom is still about four segments. It is about 1.5 hours at the reference site, so
it is no protection against a bad choice; the preview is. **Largest: 100 TB.** A maximum above the disk is allowed; the page says that the free space comes first. Staging's 50 GB of ADR 0013 stays valid.

### Demand

`C` = maximum minus quarantine (not below 0), `H` = video on the main disk, `A` = video on the archive.

| rule | starts when | goes on until |
|---|---|---|
| minimum free space, emergency reserve | as today (`hot_floor`) | floor + 1 % of the disk |
| **maximum** | `H > C` or `A > C` | `C` - 1 % of `C`, at least one segment |
| age | older than `hot_max_age` | as today; age alone never deletes from the main disk |

**Whichever comes first counts** means: the larger of the two demands. They are not added, because the same oldest segments meet both.

### Order in one tick

With neither maximum set, the planner takes today's code path. With one or both set:

| step | does |
|---|---|
| 1 | Quarantined files of a disk that is over its floor or maximum, oldest first (as today for the floor) |
| 2 | `want` = the larger demand on the main disk. `room` = what the archive can take if it gave up everything: the smaller of "free + A - floor" and `C` of the archive |
| 3 | Choose from the oldest main-disk segments: `D`, the **shortest** oldest-first list to delete so that the moves after it meet the demand; then the moves `M`, while a segment is aged or still demanded, as long as `M` fits in `room`. Usually `D` is empty |
| 4 | Archive deletions, oldest first, until the archive's own rules hold **with `M` added**. If both `D` and `M` are not empty, the whole archive goes: all of it is older than `D` |
| 5 | Execute: archive deletions, `D`, then `M`. Never more than `max_actions_per_tick` |
| 6 | Row cap of ADR 0005, last, with its own bound, unchanged |

| case | what happens |
|---|---|
| Archive missing, main disk over its maximum | the oldest is deleted from the main disk, but only after the archive was missing for **20 ticks in a row (10 minutes)**. A maximum is a wish, not a safety rule, and a disk that is mounted late must not cost video. It grows by about 1.1 GB in that time. The floor does not wait |
| "Archive returned" pass still to run (ADR 0005 section 9) | nothing is moved or deleted for a main-disk maximum until it is done; the floor works as today |
| Archive full: its room is smaller than the demand | step 3 with a non-empty `D`: the newest that fit are kept |
| Archive's free space eaten by other files (`room` = 0) | as if missing, without the wait. Its recordings stay: deleting them would not help (ADR 0005 section 6, case 4) |
| Main disk's floor cannot be reached (rolling buffer) | as today; the budget is at most the target of the maximum. The buffer's budget is cleared when a storage value changes, as its contract asks |
| Emergency reserve | unchanged, part of the floor. No maximum can lower it |
| Archive over its own maximum, main disk fine | archive's oldest is deleted; the main disk is not touched |
| Archive missing and over its maximum | its rows and files are not touched |

**Why `D` first.** Today, when the archive cannot take everything, the planner moves the oldest and then deletes the **next** ones, which are newer. With a floor this needs an archive smaller than one demand and is rare. With a maximum of 10 GB it would be normal.
Without a maximum it stays as it is ("exactly today's plan"); see the proposed follow-up.

### Why it holds

- **The archive never goes over by a move.** Step 3 gives `M <= C`. Step 4 deletes until `A' + M <= C`. All deletions come before all moves, so after any number of executed actions the sum is at most `C` or still falling from an old value. A deletion can
  fail, so the executor also keeps the running total and skips a move if `total + segment > C`. Only the storage thread writes to the archive, so the total is exact.
- **Nothing newer goes before something older.** Let every archive segment be older than every main-disk segment. Moves take the oldest that is left on the main disk, so this stays true. Within a disk the order is always oldest first. Deletions touch the main disk only if the
  archive is emptied in the same plan (step 4), is missing, or can take nothing. So the oldest of all goes first, except in the last two cases, where the older video on the archive is kept on purpose. Other exceptions: a file that cannot be deleted is skipped, and files adopted late or recorded with a wrong clock.
- **No moving back and forth.** No action moves from archive to main disk. Each segment is moved at most once and deleted at most once, so without new video the plans end. The 1 % keeps the loop from working on one segment per tick.
- **Not more than needed.** `D` is the shortest list; the archive list stops at its target. The excess is the 1 % headroom, less than one segment per disk, and in step 4 the rest of an archive that `D` would have overtaken: less than one segment.

A small model of these steps (Python, not in the repository) ran 60,000 random histories of up to 25 ticks with changing maxima, a missing archive and plans cut after 3 or 8 actions: no violation of the first three points, and every plan ended. It does not model failed actions, the rolling buffer, the
quarantine or the waiting time. It does not replace the property tests of #889.

**Unset means exactly today's plan:** #889 keeps the old planner as a test-only copy and compares both on random inputs, with the same `PlanInput`.

## 4. Taking over values while recording

| option | verdict |
|---|---|
| a channel from the API to the thread | rejected: a change from the command line would be missed |
| a shared value behind a lock | rejected: same, and one more lock |
| **the storage thread reads the table at the start of every tick** | chosen: one small query through the index handle it already uses, no new lock |

- After a save the API wakes the thread (the existing `Wake::Tick`), so a change starts when the current tick ends, else after 30 s. A tick has at most 64 actions; **"within a minute" holds unless a tick is slow** (a sleeping or failing disk).
- **A change in the middle of a tick** does not touch it: values are copied once at the start. So one plan never mixes old and new.
- If the read fails, the thread keeps its values and counts an index error. Damaged rows: section 2.
- `GET /storage` shows the values of the **last tick**, so the page can say "applies now" truthfully.

**How fast.** A deletion for a maximum gets no extra speed: 64 actions per 30 s are at most 2.8 GB a minute, about 170 GB an hour, at the reference site. This is a feature: 500 GB less takes about three hours. **Setting the value back stops the rest** after the current tick, so at most 64 more segments
(1.4 GB). What is deleted is gone. The page shows "about 340 GB still to delete" and "stop and set back", which is an ordinary change to the old value. The recorder is not slowed: it only adds files and rows.

## 5. Preview

**By the planner.** Core gets `forecast(input, new policy)`: it runs `plan` on a copy of the rows and spaces, applies the actions, and repeats until the plan is empty (at most 100 rounds, else "cannot say"). It is run for the values that apply now and for the new ones.
The difference is what the change does: a deletion that is due anyway is shown apart. It ignores the row cap and the 10 minutes. A missing archive counts as missing, and the page says so.

| shown per disk | from |
|---|---|
| deleted: bytes, from when to when; moved: bytes; kept: bytes and the oldest date | `forecast` |
| days that fit: main disk + archive | the planner's own limits, divided by the rate; the main disk counts at most `hot_max_age` |
| rate | bytes of all segments that ended in the last 7 days, or since the oldest kept one if that is less. Under 24 hours: "not known yet" |

Days are "about": the rate changes with cameras and movement. Example: archive maximum 500 GB, age 12 h: 0.5 + 500 / 160 = about 3.6 days. Without a maximum, with 25 % free and an otherwise empty archive: about 9.4 days.

It reads up to 1,000,000 rows in pages of 10,000 on a blocking thread, one preview at a time for the whole service (`503 preview_busy`), and not while a disk cannot be measured (`503 storage_unknown`). For login lifetimes the preview gives how many logins end, and whether this one does.

**Tying the confirmation to it.** The server stores the preview **in memory**: random id, session, view, the exact changes, deleted bytes, monotonic time. One per session, valid for 10 minutes, gone after a restart. The save:

1. computes the forecast **again**, whatever the page did;
2. deletes nothing and no other reason for a fresh check: saves, no question;
3. deletes something: needs the preview id with the **same** changes and view, and a fresh check (ADR 0020 section 5). Otherwise `409 confirmation_required`, with a new preview in the answer;
4. compares: the new number may be at most the **previewed one + the larger of 5 % and 2 GB** (ten minutes of recording are 1.1 GB). More is `409 preview_outdated`, with a new preview. This catches an archive that went away in between;
5. checks view, session and role again inside the write transaction, and uses the preview up.

**All storage settings take this way,** also a higher minimum free space, a lower age (with a full archive it deletes) and "back to the file value".

## 6. Restart from the web

| how | verdict |
|---|---|
| the process starts itself again (`exec`) | rejected: skips the entrypoint's key check; if the new start fails, nothing may be left to help |
| talk to Docker or systemd | rejected: the Docker socket is root on the host |
| **stop as on SIGTERM, exit 0, and let the supervisor start it** | chosen: the tested path |

**Stop.** The request completes the same shutdown future as the signal: recorders finish and index their open segments within 10 s. The answer `202` is sent first.

**Does something start it again?** The process cannot find out: a container does not see its restart policy, and systemd's `INVOCATION_ID` says nothing about `Restart=`. So the operator says it: **`WARDENLENS_SUPERVISED=1`** in the environment. `compose.yaml` sets it beside
`restart: unless-stopped`, and a tooling test requires both or none in every compose file. For systemd: `Restart=always` and `Environment=`. `on-failure` is not enough, since the exit code is 0. Not set: no button, `409 restart_not_supervised`. It is an
environment variable and not a key because it belongs to the thing that starts the process.

**Check before the stop,** without changing anything: read and validate the file, apply the overlay, load key file, certificate and key. All `FILE_ONLY` values must equal the running ones, otherwise `409 restart_check_failed` with the key: a changed address or path should be started by someone at the
host. A disk that fails between check and start cannot be excluded.

**How often.** Not in the first 5 minutes after a start (`409 restart_too_soon`, `Retry-After`). This needs no memory and also keeps clear of Docker's rule that a policy works only for a container that ran for 10 s. One at a time.

**The page** asks first ("recording stops for a short time"), then shows "restarting", asks `GET /health` every 2 s for 2 minutes, then `GET /settings`: a new start id means done, and it shows the values that apply. After 2 minutes it says that someone has to look at the host. The login survives; the fresh token does not. The gap is up to
10 s of stop plus start, walk and camera connections; **not measured**, #895 does that on a test install.

## 7. API

All under `/api/v1`, sessions only (API keys never, ADR 0020 section 6), `no-store`, CSRF `Always` on unsafe methods, bodies at most 8 KiB, unknown fields refused. In ADR 0020's route table: `key: Never`, `cameras: None`.

| route | role | body | answer |
|---|---|---|---|
| `GET /settings` | every user | | `view`; per setting `key`, `value`, `active`, `source`, `file_value`, `default`, `min`, `max`, `zero_is_none`, `unit`, `applies`, `problem`; `restart`: `needed`, `offered`, `wait_secs` |
| `POST /settings/preview` | admin | `{"view","set":{key: number or null}}` | `preview_id`, numbers of section 5, `needs_fresh_check` |
| `PATCH /settings` | admin | the same, and optional `preview_id` | `200` with the body of `GET`; all or nothing |
| `POST /settings/restart` | admin | `{"view"}` | `202` |
| `GET /storage` (exists) | as today | | per disk also `max_bytes` (`null` = none), `recordings_bytes`, `quarantine_bytes`, `over_max` |

`null` = back to the file value. `value` is what the next start will use, `active` what is used now; they differ until a restart.

| error | when |
|---|---|
| `422 invalid_settings` with one entry per key: `unknown_key`, `not_changeable`, `out_of_range` (min, max), `conflict` (other key), `too_short_for_cameras` (smallest) | all problems at once, never the first only |
| `409 settings_changed`, `confirmation_required`, `preview_outdated` | sections 2 and 5 |
| `409 restart_not_supervised`, `restart_check_failed`, `restart_too_soon` | section 6 |
| `403 fresh_check_required`, `403 forbidden`, `503 preview_busy`, `503 storage_unknown`, `503` index | |

| needs a fresh check | does not |
|---|---|
| any change whose forecast deletes video; any change of a login lifetime; restart | everything else, the preview included |

**Log.** One entry per changed key in ADR 0020's `auth_log`, in the same transaction: action `setting_changed`, object `storage.hot_max_bytes 0 -> 500000000000` (`file` for "no saved value"); also `restart_requested`. Actor is the user, or `host` for the command line. Whichever of #886 and #891 is merged first creates the table exactly as
ADR 0020 sections 9 and 11 describe; the other adds only its part. Reading it is #886's route.

## 8. Threats and residual risks

LAN attackers are out of scope (owner, 2026-12-22). In scope: what a login over the internet can reach.

| threat | what stops it | what remains |
|---|---|---|
| Copied admin session | deleting, login lifetimes and restart need the fresh token, which a cookie does not give | it can change limits, or lower the free space; both are logged and can be undone |
| Copied session **and** password | pass-list: no network, path, key, origin or mode | it can delete video down to 10 GB per disk; about 170 GB an hour, logged |
| A value that deletes everything | smallest maximum 10 GB, at most 90 % free, preview, password, slow deletion | the admin confirms it |
| A value that stops recording | `max_actions_per_tick` is file only; check for short segments; free space at least 5 % and 1 % on the web; reserve | other programs fill the shared main disk; the floor then deletes, as today |
| A value that locks out | lifetimes at least one hour; address, TLS and origins file only; `settings clear` | |
| A value that stops the start | validated when saving and again at start, by groups, else the file | a bug in the overlay; `settings clear --all` |
| Hostile text | values are numbers, keys come from a list; unknown keys from the table are shown as text, at most 64 characters | |
| Row put into the index by hand | the pass-list applies when reading too | someone with the file can do anything |

**Residual risks**

1. **A stricter file value takes over at a start** (damaged row, `settings clear`, rollback, edited file) and deletes without a preview. It is logged, and slow. Advice in `docs/deploy.md`: put the values you want to keep into the file too.
2. A maximum can be exceeded by unfinished segments, and for up to 10 minutes while the archive is missing.
3. The main disk is shared: if other files grow, the floor deletes although the maximum is not reached. The page shows other files separately.
4. A preview is a forecast. Within 5 % or 2 GB more may go, and what happens after the save (a camera more, a lost archive) is not in it.
5. `WARDENLENS_SUPERVISED=1` without a restart policy means that the service stays off after a click. The tooling test sees only our compose files.

## 9. Index changes

One step, with #890; the number is given at merge. #889 needs none.

`settings(key TEXT PRIMARY KEY CHECK (length(key) BETWEEN 1 AND 64), value INTEGER NOT NULL CHECK (value >= 0), changed_at_ms INTEGER NOT NULL) STRICT, WITHOUT ROWID`

`settings_revision(id INTEGER PRIMARY KEY CHECK (id = 1), n INTEGER NOT NULL) STRICT`, one row, raised by triggers on insert, update and delete of `settings`.

No range in a CHECK: ranges change with versions, and a bad row must be readable to be shown. Who changed it is in the log. Existing installs start with no rows: nothing changes at the update. `auth_log` comes with #886 or #891.

## Consequences

- Easier: a maximum and most limits without a shell; every value says where it comes from; new settings need one row in `SETTINGS`.
- Harder: two sources for one value; the planner has a second path until the old one can go; `docs/deploy.md` must explain "saved over file".
- Not done: a maximum per camera. It needs an order between cameras and would change the proof of section 3.

**Where others plug in**

| ticket | how |
|---|---|
| #848, #857 (motion detection) | settings **per camera** stay columns of the camera registry with their own routes (ADR 0019 section 6), not rows of `settings`. They share the page, search, error format and the log |
| #327 (camera changes, vendor accounts, search on the page) | own routes (ADR 0012); secrets go to the vault, never into `settings`. The search of the page is built once: by #894 or #327, whichever is first |

## Downstream tasks

| ticket | sections | change to the ticket |
|---|---|---|
| #889 | 3, 1 (two keys) | needs nothing else: file keys, planner, quarantine count, 10-minute wait, `GET /storage` fields, two lines in `config check` ("no maximum" if none), example config. "Never the newest first" is the order of section 3, with its exceptions. ADR 0013's downstream row for `hot_max_bytes` is done by this ticket; its optional archive and `hot_retention_secs` are not |
| #890 | 1, 2, 9 | `SETTINGS`, `FILE_ONLY`, overlay, table, `settings show` and `clear`. "Rolling back ignores them safely" becomes: the old version refuses the index, the rollback restores the snapshot, and `show --toml` carries the values over. Login lifetimes: ranges of #877 if merged, else today's. Test: every group rule with one saved and one file value |
| #891 | 4, 7, 5 (`forecast` in core; save steps 1, 2, 5) | also blocked by #879 (fresh check). Until #893 a change that deletes is always refused with `confirmation_required` (without a preview), so nothing is deleted unconfirmed in between. Viewers **read** (the ticket refuses them for changes only). Creates `auth_log` if #886 has not |
| #892 | 1, 3 (unit), 4, 7 | "still to delete" and "stop and set back"; other files = used space - recordings - quarantine. Until #893 it says that such a change is not possible yet |
| #893 | 5, 7 | preview route, stored preview, save steps 3 and 4, days that fit |
| #894 | 1, 7 | check for short segments, row-cap note, number of logins that end; blocked by #877 and #893 too |
| #895 | 6, 7 | `WARDENLENS_SUPERVISED`, tooling test, `compose.yaml`; measures the gap on a test install |
| #329 (ADR 0013's `state` commands) | 2, 9 | new tables in `state diff`; the staging compose file sets the variable too |

**Proposed follow-up:** the order "delete the oldest, move the newer" of section 3 for the floor without a maximum, where today's planner keeps older video and deletes newer when the archive is too small.

**Owner actions:** none is needed before #889. To know: the owner's plan is kept in every point. New here are the 10 minutes of waiting for a missing archive, the 10 GB smallest maximum, and that a restart button needs one line in the compose file (#895 adds it).
