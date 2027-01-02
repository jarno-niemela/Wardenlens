# 0021. Settings that can be changed in the web UI, and a maximum space for recordings

- Status: proposed
- Date: 2026-12-29
- Ticket: #888 (epic #887). The owner accepted the plan and its recommendations on 2026-12-29: one maximum per disk, not per camera.
- Amends: ADR 0005 sections 5, 6 and 9 (one table; the maximum in the planner; counting quarantined files), ADR 0004 sections 8 and 9 (a settings port in core; new routes), ADR 0013 section 7
  (`storage.hot_max_bytes` is allowed **with** an archive too, has other bounds and gets a sibling `storage.archive_max_bytes`; `hot_retention_secs` and the optional archive stay as written there)
- Amended by ADR 0022 (#948): section 7 (the bound of `auth_log` per user and day); ADR 0022 section 4.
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
| Order | the main disk comes first; the archive makes room for one move at a time; oldest out first | 3 |
| Taking over | the storage thread reads the five storage values at the start of each tick | 4 |
| Confirmation | every **stricter** storage value needs a preview and the password again; a looser one never does | 5 |
| Preview | the planner itself, run on a copy of the rows; the save runs it again and compares per disk | 5 |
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
| `recording.segment_target_secs` | 10-290 (60) | same, and the checks below | restart | short: more files than the storage loop can move; the disk fills; the row cap deletes earlier |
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
Short segments also reach the row cap of 1,000,000 earlier: five cameras at 10 s write 43,200 rows a day, so 23 days. If the row cap would come before the space, the page says so and the change needs the fresh check.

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
| `wardenlens settings clear <key>...` or `--all` | removes rows. If the file value is stricter, it prints both and that video may be deleted, and needs `--yes`. It cannot preview |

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
| quarantined files | **yes**, by allocated size | they are recordings, and without counting they could grow without limit. Not those whose deletion **failed**: else they would push good video out for ever. They raise an alert (`quarantine_undeletable`). **Any** file whose deletion failed is skipped until a rare retry, as the row cap does today, so such files never use up the actions |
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
| **maximum** | `H > C` or `A > C` | `C` - 1 % of `C` |
| age | older than `hot_max_age` | as today |

**Whichever comes first counts** means: on each disk the larger of the two demands. They are not added, because the same oldest segments meet both.

### Order in one tick (64 actions)

1. **Quarantined files of the main disk,** if it is over its floor or maximum. They never move, so they never wait for the archive.
2. **The main disk's demand and aged video, oldest first, one segment at a time:** delete from the archive only what **this** move needs, oldest first (quarantined files before video), then move. "Needs" = until the archive fits its maximum and its floor with the
   segment in it, or, while the archive is still over them, until it is no fuller than before. If the actions run out in the middle, the room stays and the next tick goes on.
3. **The archive's own excess,** with the actions that are left: quarantined files, then the oldest video, down to its target.
4. The row cap of ADR 0005, last, with its own bound, unchanged.

So a large deletion on the archive never holds up the main disk, and nothing is deleted there for moves that do not happen. The plan names the move that a deletion serves, so the executor can drop both together.

**Today's planner has this fault** when `archive_min_free_percent` is raised a lot: all archive deletions come first and share the 64 actions with the moves. From 25 to 90 % at the reference site, the first move comes after 7.6 hours; a main disk with a floor of 5 % and 46 GB free is
full after 7 hours, and recording stops. **#900** fixes it with this order; #889 and #891 build on it, so the code has one order. Without a maximum #889 changes nothing: the plan is the one of `main` after #900, compared by a test.

**Video can pass through the archive.** If more has to leave the main disk than the archive may hold, it is moved there and soon deleted, oldest first; with a clock one day ahead and an archive maximum of 10 GB, that happens to all video on the main disk but the last 10 GB. This is today's behaviour. It costs extra
writing, but the order stays right, and a change can be stopped at any time without a hole.

### An archive that cannot be used

The main disk's **maximum** is a wish, not a safety rule, and a disk that is mounted late must not cost video. So it waits, but not for ever:

- **The clock** is monotonic. It starts when the main disk is over its maximum. It starts again when moves have made the disk less over than at its start, or when the main maximum was changed (that only ever delays a deletion), and ends when it is no longer over. A single successful move or a scratch file that
  the probe could write does nothing. After **10 minutes** the oldest video is deleted from the main disk, tick after tick, down to the target.
- **"Less over" counts only what moves achieve.** Every deletion on the main disk, quarantined files included, lowers the starting value by the same amount and does not restart the clock. Otherwise each tick of deletions would start a new wait, and a large excess would take weeks.
- This covers every cause in the same way: missing, read-only, failing or too slow writes, no room because of other files, and an "archive returned" pass (ADR 0005 section 9) that does not finish. While that pass is pending nothing is moved, as today.
- **After a failed move** the room made for it stays and serves the next try; the loop keeps its size as state, because free space alone does not show it. Nothing more is deleted for moves until one succeeds, except the difference if the next segment is larger. So a failing archive costs about one segment. At most three tries per tick, as today.
- **State "cannot be used":** the last move failed **on the archive side** (ADR 0005 section 8, item 5) and none has succeeded since. A file that cannot be read on the main disk or an index error does not count. The storage thread publishes it after each tick. A fresh probe would alternate between good and bad. The forecast uses it (section 5).
- The **floor and the reserve do not wait**, as today. Without an archive tier (`disabled`, ADR 0013) the maximum does not wait either.
- Quarantined files: on the main disk they go at once (step 1); on a missing archive nothing is touched.

### Cases and what is shown

`GET /storage` gets one `limit` per disk: `none`, `ok`, `reducing`, `waiting_for_archive`, `deleting`. The planner's own states keep their meaning: a maximum alone is never a fault. The emergency reserve is part of the floor; no maximum can lower it.

| case | what happens | archive state, main disk state | `limit` |
|---|---|---|---|
| over the main maximum, archive works | moves | `Available`, `Ok` | main `reducing` |
| archive over its maximum | its oldest goes | `Available`, `Ok` | archive `reducing` |
| archive at its maximum, each move replaces the oldest | normal operation | `Available`, `Ok` | `ok` |
| over the main maximum, archive cannot be used | waits 10 minutes, then deletes | as today (`Unavailable`, `Full`, ...), `Ok` | main `waiting_for_archive`, then `deleting` with an alert |
| the archive is missing and over its maximum | its rows and files are not touched | `Unavailable`, `Ok` | archive `waiting_for_archive` |
| other files fill the archive (no room for one segment) | its video stays: deleting it would not help (ADR 0005 section 6, case 4) | `Full` or `BelowFloor`, `Ok` | as in the row before last |
| the main disk's floor cannot be reached | as today; the rolling budget is at most the target of the maximum, and is cleared when a storage value changes | as today, `RollingBuffer` or `Unsatisfiable` | as above |

### Why it holds

- **No move puts the archive over its maximum.** Each move comes after the deletions that make it fit. While the archive is still over an old value, a move never makes it fuller. A deletion can fail, so the executor checks the running total before each move; only the storage thread writes there, so the total is exact.
- **Nothing newer goes before something older.** Let every archive segment be older than every main-disk segment. Moves take the oldest that is left, so this stays true. While the archive works, video is deleted only there, oldest first, so it is the oldest of all. Exceptions: an archive that
  cannot be used (its older video stays), a file that cannot be moved or deleted, files adopted late or recorded with a wrong clock.
- **No moving back and forth, not more than needed.** Nothing moves from archive to main disk. Every deletion serves one move or the archive's own target. The excess is the 1 % and less than one segment.
- **A looser value is safe.** After a looser change, nothing is deleted that would have stayed without it, except to make room for new recordings, and except for less than the 1 % step of a limit plus two segments (the step then falls at another moment). Repeated changes do not add up. While the archive cannot be used, "room
  for new recordings" can be a lot: see residual risk 6.

**Model** (Python, not in the repository; 64 actions per 30 s, 22 MB segments, 5 a minute; "before" is round 1 of this ADR). It does not model the "archive returned" pass, the rolling buffer or slow disks. Random histories with segments of different sizes and changing values gave:
12,000 with a missing or failing archive and 1 to 64 actions per tick: no violation of the first two points, every plan ended. About 1,500 with a looser change every few ticks and a working archive: never beyond the bound. About 830 of these with an archive that fails at times: beyond it in about half, but in even more of them after
**one** change of the same size, so nothing adds up; it is residual risk 6.

| scenario | before | now | test of |
|---|---|---|---|
| S1 archive maximum 10 GB, main floor 5 %, 46 GB free | first move after 8.7 h, disk full after 7.0 h | first move in the first tick, never under 46 GB | #889 |
| S2 main maximum 10 GB with 640 GB on it, set back after 2 h | 338 GB deleted, 0 moved by then | 167 GB deleted, 171 GB moved | #889 |
| S3 writes fail, scratch file works, main maximum 100 GB, 72 h | main 555 GB, 472 GB of archive deleted | main 100 GB, at most one segment | #889 |
| S4 archive back 9 minutes after the main disk went over | not run | nothing deleted from the main disk | #889 |
| S5 looser values 3 h after the archive was away for 20 h, archive maximum 100 GB | 111 GB deleted in 6 h (round 2) | never more than without the change | #889 |
| S6 archive missing, its maximum lowered to 10 GB | forecast 0 | forecast 1410 GB on its return | #893 |
| S7 archive lost between preview and save | accepted | refused | #893 |
| S8 maximum = what is used now | forecast 0, saved without a question | forecast 14 GB; asks because of the direction | #891, #893 |
| S9 8 GB in quarantine, 100 GB video, maximum 105 GB | 4 GB of video | 4 GB of quarantined files, no video | #893 |
| S10 writes fail, scratch file works, main maximum lowered to 10 GB | forecast: all moved | forecast: 90 GB deleted there; a save after the repair is refused | #893 |
| S11 one successful move every 9 minutes, main maximum 100 GB, 48 h | main 407 GB (round 2) | main 100 GB | #889 |
| S12 640 GB on the main disk, its maximum lowered to 100 GB, archive missing | 632 GB after 6 h, 606 GB after 24 h (round 3) | 506 GB after 1 h, 101 GB after 3.5 h | #889 |
| S12 the same, writes fail | 634 GB after 6 h, 615 GB after 24 h (round 3) | 512 GB after 1 h, 101 GB after 3.7 h | #889 |

## 4. Taking over values while recording

| option | verdict |
|---|---|
| a channel from the API to the thread | rejected: a change from the command line would be missed |
| a shared value behind a lock | rejected: same, and one more lock |
| **the storage thread reads the table at the start of every tick** | chosen: one small query through the index handle it already uses, no new lock |

- After a save the API wakes the thread (the existing `Wake::Tick`), so a change starts when the current tick ends, else after 30 s. An extra tick does not shorten the 10 minutes of section 3: they are time, not ticks. A tick has at most 64 actions; **"within a minute" holds unless a tick is slow** (a sleeping or failing disk).
- **A change in the middle of a tick** does not touch it: values are copied once at the start. So one plan never mixes old and new.
- If the read fails, the thread keeps its values and counts an index error. Damaged rows: section 2.
- `GET /storage` shows the values of the **last tick**, so the page can say "applies now" truthfully.

**How fast.** A maximum gets no extra speed. At the reference site 64 actions per 30 s are at most:

| what | speed | 500 GB less take |
|---|---|---|
| deleting only (archive maximum lowered) | about 170 GB an hour | about 3 hours |
| deleting and moving (main maximum lowered, archive full) | about 85 GB an hour | about 6 hours |

If both are lowered, the main disk goes first and the times add up. This slowness is a feature. **Setting the value back stops the rest** after the current tick, so at most 64 more segments (1.4 GB) go; the row cap has its own bound (up to 64 more per disk and tick) and does not depend on these settings. What is
deleted is gone. The page shows "about 340 GB still to go" and "stop and set back". That is a looser value, so nothing can hold it up (section 5). The recorder only adds files and rows; the main disk's floor always gets its actions first.

## 5. Preview and confirmation

**The direction decides, not the forecast.** Otherwise a copied session could set the maximum to what is used now ("deletes nothing"), wait for the 1 %, and repeat.

| stricter: preview **and** fresh check, always | looser: saved at once |
|---|---|
| a maximum set or lowered; a minimum free space raised; the age lowered; "back to the file value" if that is stricter than the value that applies now; a segment length that makes the row cap come before the space, or if the rate is not known yet | everything else about storage |

**`0` (none) counts as larger than every maximum,** also when it is the file value: 0 to 500 GB is stricter, 500 GB to 0 is looser.

A looser change needs no forecast, so `preview_busy` or `storage_unknown` cannot block it. A change with both kinds goes the strict way as a whole.

**By the planner.** Core gets `forecast(input, new policy)`: section 3's steps on a copy of the rows, without the limit of 64, repeated until nothing is left to do. It goes down to the **target** (maximum - 1 %, floor + 1 %) even where the start condition is not met yet, because the
loop gets there soon. The quarantine is step 1 there too, with its sizes as input. It runs for the values that apply now and for the new ones; what the change does is the difference of the two **sets of segments**.

| shown per disk | from |
|---|---|
| deleted: bytes, from when to when; moved (and still there at the end): bytes; kept: bytes and oldest date | `forecast` |
| quarantined files that go: number and bytes | its step 1 |
| days that fit: main disk + archive | the planner's own limits, divided by the rate; the main disk counts at most `hot_max_age` |
| rate | bytes of all segments that ended in the last 7 days, or since the oldest kept one if that is less. Under 24 hours: "not known yet" |
| "the row cap comes first", with its date | rows a day; the row cap is not in the numbers above |

Example: archive maximum 500 GB, age 12 h: 0.5 + 500 / 160 = about 3.6 days. Without a maximum, with 25 % free and an otherwise empty archive: about 9.4 days.

| the archive is missing | |
|---|---|
| its maximum | forecast from the index rows **as if it were back**: "when the archive returns, 1410 GB go" |
| its minimum free space | its size is unknown. The preview says "cannot tell how much". Confirmation as always |
| the main disk | as section 3: deleted, after 10 minutes. The same if the archive "cannot be used" |

"Cannot tell" (also after 100 rounds) is shown as such and never treated as 0. A stricter change is refused (`503 storage_unknown`) while the main disk cannot be measured, the index cannot be read or no tick has run since the start.
It reads up to 1,000,000 rows in pages of 10,000 on a blocking thread, one at a time for the whole service (`503 preview_busy`). For login lifetimes the preview gives how many logins end, and whether this one does.

**Tying the confirmation to it.** The server keeps the preview **in memory**: random id, session, view, the exact changes, and per disk: bytes, newest deleted time, archive state (available, cannot be used, missing, disabled; as the storage thread last published it). One per session, 10 minutes by the monotonic clock, gone after a restart. The save of a stricter change:

1. needs the preview id with the **same** changes and view (else `409 confirmation_required`), and a fresh check (ADR 0020 section 5; else `403 fresh_check_required`);
2. runs the forecast **again** and compares **each disk**. It is `409 preview_outdated`, with a new preview, if the archive state is another one, if a disk loses more than previewed + **2 GB or twice the measured ten-minute rate, whichever is larger**, if its newest deleted video is more than
   20 minutes newer than previewed (only if the preview deleted something there), or if a number has become "cannot tell";
3. checks view, session and role again inside the write transaction, and uses the preview up.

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

> Amended by ADR 0022 (#948): with the two new actions of ADR 0020 section 9 the bound is 1043 rows per user and day, not 880 (ADR 0022 section 4).

All under `/api/v1`, sessions only (API keys never, ADR 0020 section 6), `no-store`, CSRF `Always` on unsafe methods, bodies at most 8 KiB, unknown fields refused. In ADR 0020's route table: `key: Never`, `cameras: None`.

| route | role | body | answer |
|---|---|---|---|
| `GET /settings` | every user | | `view`; per setting `key`, `value`, `active`, `source`, `file_value`, `default`, `min`, `max`, `zero_is_none`, `unit`, `applies`, `problem`; `restart`: `needed`, `offered`, `wait_secs` |
| `POST /settings/preview` | admin | `{"view","set":{key: number or null}}` | `preview_id`, numbers of section 5, `needs_confirmation`, `needs_fresh_check` |
| `PATCH /settings` | admin | the same, and optional `preview_id` | `200` with the body of `GET`; all or nothing |
| `POST /settings/restart` | admin | `{"view"}` | `202` |
| `GET /storage` (exists) | as today | | per disk also `max_bytes` (`null` = none), `recordings_bytes`, `quarantine_bytes`, `limit` |

`null` = back to the file value. `value` is what the next start will use, `active` what is used now; they differ until a restart.

| error | when |
|---|---|
| `422 invalid_settings` with one entry per key: `unknown_key`, `not_changeable`, `out_of_range` (min, max), `conflict` (other key), `too_short_for_cameras` (smallest) | all problems at once, never the first only |
| `409 settings_changed`, `confirmation_required`, `preview_outdated` | sections 2 and 5 |
| `409 restart_not_supervised`, `restart_check_failed`, `restart_too_soon` | section 6 |
| `403 fresh_check_required`, `403 forbidden`, `503 preview_busy`, `503 storage_unknown`, `503` index | |

| needs a fresh check | does not |
|---|---|
| every stricter storage change (section 5), whatever the forecast says; any change of a login lifetime; restart | everything else, the preview included |

**Log.** In ADR 0020's `auth_log`, in the same transaction. Actor is the user, or `host` for the command line. Two actions, `setting_changed` and `restart_requested`, both of the kind "all others" of ADR 0020 section 9: never refused. They do not use its 100 rows, but have an allowance of their own:

- `setting_changed`: from the first change on, **one merged row per user and key** in 24 hours, with the **first old and the last new** value: `storage.hot_max_bytes 0 -> 500000000000` (`file` for "no saved value"), a count and the time of the last one. So noise on one key cannot hide another. `restart_requested`: one merged row.
- That is at most 21 + 1 = 22 rows a day, so ADR 0020's bound per user and day becomes 858 + 22 = **880** (a full log still lasts 11 days), and a copied cookie alone can write 102 + 19 = 121 rows (82 days): the two login lifetimes and a restart need the fresh check. The service log has every single change.

Whichever of #886 and #891 is merged first creates the table as ADR 0020 sections 9 and 11 describe; the other adds only its part. Reading it is #886's route.

## 8. Threats and residual risks

LAN attackers are out of scope (owner, 2026-12-22). In scope: what a login over the internet can reach.

| threat | what stops it | what remains |
|---|---|---|
| Copied admin session | every stricter storage value, login lifetimes and restart need the fresh token, which a cookie does not give, however small the step. Exception: residual risk 6 | it can change the other limits or loosen storage values, so more video is kept and the shared disk gets fuller (at least 5 % stay free); logged, can be undone |
| Copied session **and** password | pass-list: no network, path, key, origin or mode | it can delete video down to 10 GB per disk, at most about 170 GB an hour; logged |
| A value that deletes everything | smallest maximum 10 GB, at most 90 % free, preview, password, slow deletion | the admin confirms it |
| A value that stops recording | `max_actions_per_tick` is file only; check for short segments; free space at least 5 % and 1 % on the web; reserve | other programs fill the shared main disk; the floor then deletes, as today |
| A value that locks out | lifetimes at least one hour; address, TLS and origins file only; `settings clear` | |
| A value that stops the start | validated when saving and again at start, by groups, else the file | a bug in the overlay; `settings clear --all` |
| Hostile text | values are numbers, keys come from a list; unknown keys from the table are shown as text, at most 64 characters | |
| Row put into the index by hand | the pass-list applies when reading too | someone with the file can do anything |

**Residual risks**

1. **A stricter file value takes over at a start** (damaged row, `settings clear`, rollback, edited file) and deletes without a preview. It is logged, and slow. Advice in `docs/deploy.md`: put the values you want to keep into the file too.
2. A maximum can be exceeded by unfinished segments, by quarantined files that cannot be deleted, and on the main disk by 10 minutes of recording each time the archive cannot be used.
3. The main disk is shared: if other files grow, the floor deletes although the maximum is not reached. The page shows other files separately.
4. A preview is a forecast. About 2 GB per disk more may go, and what happens after the save (a camera more, a lost archive) is not in it.
5. `WARDENLENS_SUPERVISED=1` without a restart policy means that the service stays off after a click. The tooling test sees only our compose files.
6. **A looser value can keep video on the main disk that would have been safe on the archive.** If the archive then fails for more than 10 minutes and the main disk is at its maximum, each new recording pushes out the oldest there. Model, age 12 to 17 h, archive failing 20 minutes in every hour, 3 days: 95 GB. It needs a
   failing archive, which raises an alert, and it needs no password.

## 9. Index changes

One step, with #890; the number is given at merge. #889 needs none.

`settings(key TEXT PRIMARY KEY CHECK (length(key) BETWEEN 1 AND 64), value INTEGER NOT NULL CHECK (value >= 0), changed_at_ms INTEGER NOT NULL) STRICT, WITHOUT ROWID`

`settings_revision(id INTEGER PRIMARY KEY CHECK (id = 1), n INTEGER NOT NULL) STRICT`, one row, raised by triggers on insert, update and delete of `settings`.

No range in a CHECK: ranges change with versions, and a bad row must be readable to be shown. Who changed it is in the log. Existing installs start with no rows: nothing changes at the update. `auth_log` comes with #886 or #891.

## Consequences

- Easier: a maximum and most limits without a shell; every value says where it comes from; new settings need one row in `SETTINGS`.
- Harder: two sources for one value; `docs/deploy.md` must explain "saved over file".
- Not done: a maximum per camera. It needs an order between cameras and would change the proof of section 3.

**Where others plug in**

| ticket | how |
|---|---|
| #848, #857 (motion detection) | settings **per camera** stay columns of the camera registry with their own routes (ADR 0019 section 6), not rows of `settings`. They share the page, search, error format and the log |
| #327 (camera changes, vendor accounts, search on the page) | own routes (ADR 0012); secrets go to the vault, never into `settings`. The search of the page is built once: by #894 or #327, whichever is first |

## Downstream tasks

| ticket | sections | change to the ticket |
|---|---|---|
| #900 (planner bug) | 3 (order) | archive deletions hold up the main disk; before #889 and #891 |
| #889 | 3, 1 (two keys) | needs this ADR and #900. File keys, planner, quarantine count, the 10-minute clock, `limit` in `GET /storage`, two lines in `config check`, example config. S1 to S5, S11 and S12 are tests, and "a looser value is safe" is a property test. ADR 0013's downstream row for `hot_max_bytes` is done by this ticket; its optional archive and `hot_retention_secs` are not |
| #890 | 1, 2, 9 | `SETTINGS`, `FILE_ONLY`, overlay, table, `settings show` and `clear`. The old version refuses the index: a rollback restores the snapshot, and `show --toml` carries the values over. Login lifetimes: ranges of #877 if merged, else today's |
| #891 | 4, 5 (direction), 7 | also blocked by #879 and #900. Both checks of the segment length are on the server here; the row-cap case is refused until #893. No forecast here: until #893 every stricter storage change is refused with `confirmation_required`, so nothing is deleted unconfirmed in between. Viewers **read**. Creates `auth_log` if #886 has not. S8: repeated saves at the present use are all refused |
| #892 | 1, 3 (unit), 4, 7 | "still to go" and "stop and set back"; other files = used space - recordings - quarantine. Until #893 it says that a stricter value cannot be saved yet |
| #893 | 5, 7 | `forecast` in core, preview route, stored preview, the save of stricter changes, days that fit. S6 to S10 are tests |
| #894 | 1, 7 | the page only: shortest length, row-cap note, number of logins that end; also blocked by #877 and #893 |
| #895 | 6, 7 | `WARDENLENS_SUPERVISED`, tooling test, `compose.yaml`; measures the gap on a test install |
| #329 (ADR 0013's `state` commands) | 2, 9 | new tables in `state diff`; the staging compose file sets the variable too |

**Owner actions:** none is needed before #889. To know: the owner's plan is kept in every point. New here: the 10 minutes of waiting for a missing archive, the 10 GB smallest maximum, that every stricter storage value asks for the password (not only one that deletes at once), and that a restart button needs one line in the compose file (#895 adds it).
