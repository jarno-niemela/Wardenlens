# 0020. User management in the web UI, API keys with limited rights, lasting login and passkeys

- Status: proposed
- Date: 2026-12-29
- Ticket: #876 (epic #875). The owner accepted the plan and its recommendations on 2026-12-29. The passkey code (section 8) was approved by the owner on 2026-12-29: own checks on `aws-lc-rs`.
- Replaces in ADR 0009: section 1 "no API to mint tokens", "only through the CLI" and the principal key of a token; 2.6 "CLI-only", "no API that creates a user"; 3.3 `Max-Age`; 3.4 lifetimes and what `expires_at_ms`
  means; 3.5 which session is evicted; 3.6 what ends a session and the clearing cookie of a `401`; 6.2 what a bearer token may reach; 7 the statement that writes `last_seen_ms`; 8.2 the defaults of the two session keys; "Tokens still never expire" (Consequences). The rest of ADR 0009 stands.
- Amended by ADR 0022 (#948): sections 4, 6, 9 and 11 (the right `control_cameras` for a user and a key, and the bound of the log); ADR 0022 section 4.
- Amends: ADR 0004 section 9 (tokens), ADR 0005 section 5 (`api_tokens`: rows can be deleted), ADR 0007 section 9 and ADR 0008 sections 6 and 7 (principal of a key, early re-validation), ADR 0012 section 10 and ADR 0014 section 5 (which routes a
  key may use), ADR 0013 (follow-up #569: which commands take the lock; new tables in `state diff`)

Number 0018 stays reserved (ADR 0017). Names are synthetic. Sources were read on 2026-12-29: [WebAuthn] = W3C Recommendation, Level 3, 25 August 2026, <https://www.w3.org/TR/webauthn-3/>;
[Cookies] = <https://www.ietf.org/archive/id/draft-ietf-httpbis-rfc6265bis-22.txt>; crate facts from the crates.io API and docs.rs. Nothing was installed or built.

## Context

A login ends after 12 h without use and after 7 days at the latest, so people keep typing passwords. Users and tokens are managed only on the host. A token is `viewer` or `admin` for
every camera, for ever, and has no owner.

**What runs today** (read from the code): `serve` uses form A of ADR 0009 section 7, so every request reads its session, user or token from the index; the snapshot, its poll and the
flusher do not exist yet. `last_seen` is written by the request, at most once a minute. Expired rows are removed only at a login. Open streams, sockets and downloads are checked again every
30 s. `user role` does **not** end sessions. `user enable` and `auth rotate-csrf-key` do not exist. A new password does **not** unlock a name that the throttle has locked (ADR 0009 section 5.3 wants it;
`clear_name` has no caller): today only 15 minutes or a restart do. #878 builds it (section 2). The decisions below hold for form A and form B.

## Decision

A login lasts while it is used (1) and can be ended at once (2, 3). Admins manage users in the web UI, and what gives access needs a second secret that a copied cookie does not have (4, 5). Keys have an owner and
limited rights; existing tokens belong to the host (6). Passkeys work for one configured name (7), with **own checks on `aws-lc-rs`, approved by the owner on 2026-12-29** (8). Changes are logged (9).

## 1. Lasting login (#877)

**One column says when a session ends.** `sessions.expires_at_ms` now means "ends at this moment unless it is used before":

`expires_at = min(last_seen + idle, created_at + absolute)`; without an absolute limit only the first term. `now >= expires_at` is ended, at the exact millisecond.

- **Use moves it.** A request that passed all checks and finds `last_seen` 60 s old or more writes both columns in one statement:
  `UPDATE sessions SET last_seen_ms = ?now, expires_at_ms = ?end WHERE digest = ? AND last_seen_ms < ?now AND expires_at_ms > ?now`. It is never an upsert. A deleted session stays
  deleted, an ended one stays ended, and two requests at once cannot move it back. The re-validation of a stream still moves nothing.
- **Every start of `serve`** applies the rule for old rows below, lowers `expires_at_ms` to what the configured limits allow, then deletes ended rows. So a shorter setting works at once, and a longer one gives time only to
  sessions that are still alive when they are next used.
- No migration is needed. After a rollback the previous version reads the absolute end from the row, which can now be 400 days ahead. So only its 12 h without use apply to such rows, not its
  7 days. It also refuses a config with `session_absolute_secs = 0` or an idle time over 604800, so those lines must go first. `docs/deploy.md` says both.

| key | old default, range | new default, range |
|---|---|---|
| `auth.session_idle_secs` | 43200; 600 to 604800 | **34560000** (400 days); 600 to 34560000 |
| `auth.session_absolute_secs` | 604800; 3600 to 2592000 | **0 = none**; 0, or 3600 to 34560000 |

- **Installs:** unset keys get the new defaults. Explicit values keep their meaning, even when they equal the old defaults; every old value is still valid. `serve` logs both limits at start.
- **If only `absolute` is set,** the default for `idle` is `min(400 days, absolute)`. Otherwise such an install would no longer start (`idle > absolute` is refused). An explicit `idle` above
  a non-zero `absolute` is still refused.
- An install that sets only `idle` loses the former 7-day limit. `docs/deploy.md` says so.

**Cookie.** `Max-Age` is the time left to the absolute limit, at most 34560000. [Cookies] 5.5 tells browsers to cut longer lifetimes and recommends 400 days as the limit; a browser may choose less.
The cookie is sent again by **`GET /api/v1/session` only**, the call each page load makes. It has the same id, so it grants nothing.

Rejected: sending it with every response (it would sit on media and in caches, and could overtake a logout), or once a day (the server cannot see a cookie's age, so it needs another column). The cost of the
bootstrap: a page that stays open for 400 days without one reload loses its cookie; accepted.

A renewed cookie that arrives after a logout brings back a dead id and gets `401`. In the worst case it overwrites the cookie of a login made in the same moment, and that person logs in again.
With no absolute limit the bootstrap field `absolute_expires_at_ms` repeats `idle_expires_at_ms`, so old pages can still read the body.

**Sessions at the update** keep working: a row holds login + 7 days, and its next use gives it the new end. A session that had passed its 12 h stays ended: while neither key is set, **every** start deletes
rows with `expires_at = created_at + 7 days` and `last_seen + 12 h <= now`. The new version never writes such a row under its defaults.
A device that was not used since the update still has the old row, so a later restart can log it out too, once. If `idle` is set, that value applies to old and new rows alike. **Residual:** if
only `absolute` is set, old and new rows look the same, so such a session can be used again until its absolute end.
**Residual:** a configured limit can also give a new row an end of exactly login + 7 days (either key at 604800). When the keys are removed later, the next start takes such a row for an old one and deletes it if it
was not used for 12 h, although its own limit allowed more. That device logs in once more; nothing that ended comes back. `docs/deploy.md` says so.
A cookie from before the update keeps its 7 days from the login until the page is loaded once.

**Limits: 8 per user, 512 in total, as today.** A ninth login first removes ended rows, then that user's session with the oldest `last_seen` (then the oldest row), never the new one. Today
the first login goes, which with a long life would be the tablet on the wall. 512 is 64 users times 8, so the total can never push out somebody else's session; #877 pins that product with a
test. Only a person with the user's password can fill the 8.

**Clock.** Stored times are wall-clock times.

| event | effect |
|---|---|
| jumps back | sessions live longer by the jump; `last_seen` never moves back |
| jumps forward by less than the idle time | a session used meanwhile lives longer by the jump, at most 400 days more |
| jumps forward beyond it | sessions read as ended; a login or a start in that time deletes them; people log in again |
| before 2000 or after 2099 | `503`, as today |

**The session id does not change at intervals.** With two tabs, one still sends the old id while the other gets the new one. Accepting both for a while gives a thief the same time, and
refusing the old one logs people out on bad networks. A thief who can read an `HttpOnly` cookie on the device can read the next one too. The id changes at login and at the own password change.

## 2. What ends a login

| event | which sessions end |
|---|---|
| logout; "log out this device" | that one |
| "log out all others"; "log out all"; an admin or `user logout` for a user | all but this one; all; all |
| own password change | all; this page gets a **new** session in the same transaction, so a copied cookie dies too |
| new password by an admin or `user passwd`; switching the password off | all; when a user switches it off, this page gets a new session, as above |
| disabled, deleted, role changed to another role | all of that user |
| passkey removed | those that began with it |
| 400 days unused, absolute limit, ninth login | that one; that one; the least recently used |
| `auth rotate-csrf-key` (when it exists) | none; pages fetch the new token (ADR 0009 section 3.2) |
| user enabled, passkey added or renamed, key created or revoked | none |

A new session for "this page" keeps the `passkey_id` of the old one, so removing a lost passkey still ends it; if that passkey is removed in the same step, it is `NULL`.

The rows are deleted in the transaction that makes the change. This includes the role change, which today ends nothing (#877).

**How fast.** The next request is refused at once in form A, and within about 2 s in form B. For open streams, sockets and downloads #878 adds one task in `serve`: it reads
`auth_generation.n` once a second through the read-only `IndexReader`, and when the number moved it asks every re-validation to look **now**. So a change by the web or by the command line ends
them **within about 2 s**. If the poll fails, the 30 s check still ends them (30 s plus at most 5 s). Other writes to `users`, such as preferences, wake it too, at most once a second.
The same task compares each user's name, `password_changed_at_ms`, `disabled` and role with its last look and clears the throttle counters of a changed name (`clear_name`, ADR 0009 section 5.3), for
changes by the web and by the command line. An early look that fails is not a failed period, and at most one lookup per stream runs.
The re-validation of a key also checks its end date, its permission and its camera.

**A `401` no longer clears the cookie (#879).** Another tab may still have a request with the old id on its way when the new cookie is set; clearing would delete the new one. Only the logout clears.
Before a page shows the login after a `401`, it asks `GET /api/v1/session` once and goes on if that finds another session than the refused one. (With the same one the server
contradicts itself; the login then shows, so the page cannot go round for ever.) After a confirmed logout it does not ask.

## 3. My devices (#878)

- **Name in the API:** `public_id`, 16 hex digits, random, unique, not derived from the id or its digest. It works only for the owner's sessions; any other value is `404`.
- **Device name:** the server reads `User-Agent` (at most 512 bytes) and stores one text from a fixed list, browser and system, such as `Firefox on Android`; anything else is `Unknown browser`.
  The raw header is not stored, so no foreign text reaches the page. A client can lie, but only within the list.
- **Shown:** name, first use, last use (accurate to about a minute), password or passkey, "this device". No address is stored or shown.

| route | does |
|---|---|
| `GET /api/v1/me/sessions` | the caller's sessions |
| `DELETE /api/v1/me/sessions/{public_id}` | ends one; `204` or `404` |
| `POST /api/v1/me/sessions/end` | `{"which":"others"}` or `{"which":"all"}`; `204`; `all` also clears the cookie |
| `DELETE /api/v1/users/{id}/sessions` | admin: ends all of a user; `204` also if there was none |

Command line: `user logout <name>` and `user logout --all`.

## 4. Users over the API (#879, #880, #881)

> Amended by ADR 0022 (#948): `PATCH /users/{id}` also takes `control_cameras`, and the command line gets `user control` (ADR 0022 section 4).

All routes need an admin's **session**, CSRF `Always` on unsafe methods, `no-store`, a body of at most 1 KiB and no unknown keys. All changes need a fresh check, except ending logins (section 5).

| route | body | answer |
|---|---|---|
| `GET /api/v1/users` | | id, name, role, disabled, created, must change, password on or off, number of passkeys, active keys and logins |
| `POST /api/v1/users` | `{"name","role"}` | `201` with the user and `password`, once |
| `PATCH /api/v1/users/{id}` | exactly one of `role`, `disabled` | `200` with the user |
| `GET /api/v1/users/{id}/access` | | that user's passkeys and active keys: name, created, last use; for the question at a new password |
| `POST /api/v1/users/{id}/password` | `{"remove_passkeys":bool,"revoke_keys":bool}` | `200` with `password`, once |
| `DELETE /api/v1/users/{id}` | | `204`; sessions, keys and passkeys go too |
| `POST /api/v1/me/password` (every user) | `{"current","new","remove_passkeys":bool,"revoke_keys":bool}` | `200`: bootstrap body, new cookie, fresh token |

New errors: `409 last_admin`, `409 own_account`, `409 name_taken`, `409 user_limit`, `422 invalid_name`, `422 invalid_password`, `403 fresh_check_required`, `403 verification_failed`,
`403 password_change_required`, `429 too_many_changes` (section 9). A wrong current password is `403`, never `401`, because pages read `401` as "logged out". Every route and error is in the OpenAPI document.

- **Last active admin.** A change that can take away an active admin (disable, delete, demote) counts `role = 2 AND disabled = 0` before and after it, inside `BEGIN IMMEDIATE`. It is refused only if the number goes
  from at least one to none. Other changes are never refused for this, so a rescue works when there is no admin. SQLite has one writer at a time, across processes too, so two requests at once, or a
  request and the command line, cannot both pass. The rule is in the index crate, so no caller can forget it.
- **Every change made with a session is checked again in its own write transaction:** the session row is alive and the user active; for admin routes, still admin. This covers `/users`, `/keys` and every
  write below `/me`. The own password change also needs `password_changed_at_ms` to be the value it read before it checked the password. If any of this fails: `401`, and nothing is written. So
  a request that was still hashing cannot undo an admin's reset, and a key or passkey cannot slip in after it. Of two admins who disable each other, the second gets `401`.
  Counts are decided there too: `key_limit`, `user_limit`, `passkey_limit`, `last_passkey`, `passkeys_needed`, and the comparison of a passkey's counter. So two requests at once cannot both take the last place.
- **`password_changed_at_ms` moves** at every new password and when the password is switched off or on, by the rule of ADR 0009 section 5.2. So a login with the old password that is still running gets no session.
- **Own account:** an admin cannot disable, delete or demote themselves or use `POST /users/{id}/password` on themselves (`own_account`). They use `/me/password`.
- **A new password does not remove passkeys or keys by itself, and it is never silent about them.** Somebody who knew the old password may have added one. The own page, the admin's page and `user passwd` list both with
  name, creation and last use, and offer to remove them. The answer is "keep" unless the person chooses otherwise. In the API both fields are required; there is no default.
  #879 brings `GET /me/keys`, `GET /me/passkeys` and `/users/{id}/access` with empty lists, and the two fields have nothing to remove yet. #882 fills the keys and #884 the passkeys, in all of them and on both pages.
- **Command line.** It stays the way back in. New: `user enable`, and `--force` for a change that takes away the last active admin (without it: refused). `user passwd` also switches the password on
  again and clears "must change"; `--remove-passkeys` and `--revoke-keys` are optional.
- **At the same time as `serve` (#569).** `user`, `token` and `auth` commands must work while the service runs, or the rescue path needs an outage. Each is one short transaction, which SQLite
  orders by itself. So #569 does **not** make them take `wardenlens.lock`. The holder check of ADR 0013 stays their guard; whether `import` and the `camera` commands that write
  take a lock is an open decision of the owner (ADR 0013, "Follow-up #569").
  **Residual:** such a command that opens the index between the last holder check and the first rename of a restore (microseconds to the length of a copy) can write into the file that is replaced, and its change is
  lost. `docs/deploy.md`: no such command during a restore; check with `user list` afterwards.
- **Generated password:** always generated, never chosen by the admin. 20 characters from `0-9 a-z` without `i l o u` (32 characters, so 5 random bits each and no bias), 100 bits from
  `getrandom`, shown in groups of five with `-`, which belong to the password. If the source fails: `503`, nothing changed. A lost answer is cured by asking for another one.
- **Must change at next login** is a mark on the user. Until it is gone, a session of that user reaches only `GET` and `DELETE /api/v1/session`, the fresh check, `GET /me/passkeys`, `GET /me/keys` and `POST /me/password`; the rest is
  `403 password_change_required`. The layer enforces it from a column of the route table, sockets included. The bootstrap has a new field `must_change_password`, so the page shows the right form at once. The user's API keys are not affected. The new password must differ from the current one.
- **Own password** needs the current one, or a fresh check **by passkey** instead of it (`current` is then left out).

## 5. Fresh check (#879)

| how to remember it | verdict |
|---|---|
| a time on the session | rejected: a copied cookie shares it. The thief waits until the owner confirms something, then adds an admin |
| **a second secret, only in the page's memory** | chosen: the cookie alone is never enough; a reload asks again |
| ask for each action | rejected: tiring, and it teaches people to type the password anywhere |

- `POST /api/v1/session/verify` with `{"password"}` or a passkey answer (challenge from `/session/verify/options`) returns `{"fresh_token","valid_secs":600}`. A login and an own password change return one too, as the field `fresh` of their body; the bootstrap never does.
  Both routes: any session, CSRF `Always`, `no-store`, body at most 8 KiB, no unknown keys. Errors of the check: `403 verification_failed`, `429 too_many_attempts`, `503`; of the options: section 7.
- The token is 32 random bytes. The server keeps its SHA-256 **in memory** with the session digest, the method and a monotonic start time. One per session (a newer one replaces it), so at most
  512. It ends at 600 s exactly, with its session, and at a restart. A clock change does nothing to it.
- **By passkey, only the session's own user counts** ([WebAuthn] 7.2, user known from the cookie). `/session/verify/options` sends that user's credential ids in `allowCredentials`. The credential's user must be the
  session's user, and a `userHandle`, if present, must be theirs. Otherwise `403 verification_failed`. Without this a viewer with an admin's copied cookie could confirm with their own passkey.
- The page sends it as `X-Wardenlens-Fresh`, which joins the headers that are never logged. Missing, old or foreign is `403 fresh_check_required`; the page asks and then repeats the action.
- **Throttle, by password:** the check and the own password change go through the same admission, hash queue and counters as a login, with the session's user name. So a person with a copied cookie gets no
  more guesses than at the login. While someone locks that name from outside, an admin cannot confirm by password. **By passkey** the name's counters are neither read nor written (section 7), so that still works.

| needs a fresh check | does not |
|---|---|
| add, enable, disable or delete a user; change a role; set a user's new password | end logins, own or others'; the own password (it asks for the current one) |
| create **any** API key | revoke a key |
| add or remove a passkey; switch the password off | rename a passkey |

The epic asks for it only for admin keys. Here it covers every key and passkey, because both outlive the login that made them. What only takes access away must be quick in an emergency.

## 6. API keys (#882, #883)

> Amended by ADR 0022 (#948): one more permission, `control_cameras` (ADR 0022 section 4).

A key is today's token (`wl_<id>_<secret>`, only the SHA-256 stored, dummy comparison for unknown ids), plus:

- **Owner:** a user, or **the host**. The table says which in `owner_kind`, which has no default, so an insert that forgets the owner fails instead of making a host key.
- **Permissions:** `live`, `recordings`, `events`, `storage`, `manage_cameras`. At least one. `manage_cameras` can be chosen only by an admin.
- **Cameras:** all, or a list of 1 to 64 that exist. **End date:** optional, in the future, at most 10 years. `now >= end` is `401`.
- Rights never change after creation; a different set needs a new key. At most 20 active keys per user; of a user's ended keys the newest 50 rows stay. The total of 10,000 rows stands.
  So rows can now be deleted, and a deleted id (40 random bits) could in theory be given out again. That is harmless: the new key has a new secret, so the old one stays invalid.

**Effective rights = the key's rights and the owner's rights now,** read together at every request. Owner disabled: `401` for all their keys; they work again when the user is enabled, and the page
says so. Owner deleted: the keys are deleted. Owner demoted: `manage_cameras` stops, the rest works. A new camera belongs only to keys for "all". A deleted camera leaves the
lists; an empty list means none, never all; a new camera with the old id is not in it.

**Existing tokens belong to the host.** Giving them to an admin would end them when that admin is disabled, which changes their rights. They get all cameras, no end date and: `viewer` = `live`,
`recordings`, `events`, `storage`; `admin` = these and `manage_cameras`. Admins see and revoke them, and only someone on the host can make more.

**Command line.** `token create --name <label> [--role viewer|admin] [--user <name>]`. `--role` stays, default `viewer`, as a short form for the two sets above, all cameras, no end date. Without `--user` the key belongs
to the host, so the rescue `token create --role admin` and the restream token of ADR 0013 work as before. With `--user` the limits of that user apply; `--role admin` for a viewer is refused. **Single permissions, cameras
and an end date: web only.** `token list` shows owner, permissions, cameras and end; `token revoke` works on every key.

**Caps.** All keys of one user share one principal, separate from the user's sessions; otherwise a viewer could take every socket with 20 keys. A host key keeps its own, as today.

| routes | sessions | key needs | cameras |
|---|---|---|---|
| `GET /health`, `POST /session`, `/session/passkey`, `/session/passkey/options` | public | ignored | |
| `GET`, `DELETE /session`; `POST /session/verify`, `/session/verify/options`; all of `/me/...` | every user | **never** | |
| `/users`, `/keys`, `/auth-log` and below | admin | **never** | |
| `GET /openapi.json` | every user | any key | |
| `GET /cameras`, `/cameras/{id}` | every user | one of `live`, `recordings`, `events`, `manage_cameras` | filtered; path |
| `GET /recordings` | every user | `recordings` | filtered |
| `GET /recordings/{id}/file` | every user | `recordings` | the segment's camera |
| `GET /cameras/{id}/clip`, `/recap` | every user | `recordings` | path |
| `GET /cameras/{id}/live`, `/live/ws` | every user | `live` | path |
| `GET /live/capabilities` | every user | `live` | none in it |
| `GET /events`, `/events/ws` | every user | `events` | filtered |
| `GET /storage` | every user | `storage` | none in it |
| later: `/cameras/{id}/...` changes and pins (ADR 0012) | admin | `manage_cameras` | path |
| later: `/vendors`, `/vendor-accounts`, `/cameras/{id}/vendor-grants/...` (ADR 0012; a grant hands out a shared account), adding a camera | admin | `manage_cameras` and all cameras | |
| later: `GET /mode`; `PUT /mode` (ADR 0014) | every user; admin | any key; **never** | |

All paths are under `/api/v1`. The key routes (sessions only, body at most 8 KiB, no unknown keys, `no-store`):

| route | body | answer | own errors |
|---|---|---|---|
| `GET /me/keys` | | id, name, permissions, cameras, created, last use, end, active or not | |
| `POST /me/keys` (fresh check) | `{"name","permissions":["live"],"cameras":"all" or ["cam-a"],"expires_at":time or null}`, all required | `201`: the same fields and `key`, once | `403 permission_needs_admin`; `409 key_limit` (20), `409 key_store_full` (10,000); `422 invalid_name`, `invalid_permissions`, `unknown_camera`, `invalid_expiry`; `429 too_many_changes` |
| `DELETE /me/keys/{id}` | | `204`, also if it had ended | `404` for an unknown or foreign id |
| `GET /keys` (admin) | | as `/me/keys`, plus `owner`: `{"kind":"host"}` or `{"kind":"user","id","name"}` | |
| `DELETE /keys/{id}` (admin) | | `204`, also if it had ended | `404` |

**Enforcement.** Each row of `ROUTES` gets three fields without a default: `key` (`Never`, `Any`, `AnyOf(..)`), `cameras` (`None`, `Path`, `Filtered`) and `while_must_change`. A row without them does not
compile; a route without a row is `403` and fails today's loop test. The layer refuses a missing permission with `403 forbidden` before it looks at a camera. For `Path` it answers for a camera that
is not allowed exactly what the route answers for an unknown one (`404 not_found`). For `Filtered` the handler gets a `CameraScope`, and the store functions **require** it as an argument. A test calls
each `Filtered` and `Path` route with a key for one of two cameras.

- **Filter in the query, not after it,** so page sizes and cursors give nothing away. `?camera=` with a camera that is not allowed answers as for an unknown one.
- **`/events/ws`** filters each socket's messages, snapshot and `camera_health` included; `storage_alert` needs `storage` as well.
- **Residual:** segment and event ids are counted over all cameras, so gaps show that something else is recorded. A key sees the `host` of its cameras, as a viewer does today.

## 7. Passkeys (#884, #885)

**Name.** The RP ID is a domain name; browsers refuse an address ([WebAuthn] 5.1.3 step "effective domain", 5.1.4) and accept `https`, or `http` for `localhost` only (section 4, "Relying Party
Identifier"). New key **`auth.passkey_origin`**, for example `https://nvr.example`: it must be one of the allowed origins and hold a name. Its host is the RP ID; the origin must match exactly
(13.4.9). Unset means passkeys are off and the routes answer `409 passkeys_off`. It is not guessed from `api.allowed_origins`: a second name there would silently change or stop everybody's passkeys.

| setup | passkeys |
|---|---|
| `tailscale serve` | yes: `https://nvr.example.ts.net`, a public certificate (ADR 0015 F2). The name is then in public certificate logs (Tailscale's documentation) |
| own authority | yes, on each device that trusts it. That browsers refuse a page with a certificate warning is known behaviour, but **not verified** from a source here; #885 checks it |
| bare address | no; the page says which name to use (after login) |
| two names (LAN and tailnet) | only the configured one; the other keeps passwords |
| staging | its own host name (ADR 0013), so its own passkeys |

If the name changes, all passkeys stop and everyone registers again. Each passkey stores its RP ID, and `serve` warns at start with the **number** of users who have the password off and no passkey for the
current name.

| topic | decision | source |
|---|---|---|
| User verification | `required` in both ceremonies; the UV bit must be set | 7.1, 7.2, 5.8.6 |
| User name first? | no: `residentKey: "required"`, empty `allowCredentials`. The options are the same for everybody, so they tell nothing about names | 5.4.6, 13.4.7, 14.6.2 |
| User handle | 64 random bytes per user, made at the first registration; must match at login | 14.6.1, 7.2 |
| Algorithms | `-8` EdDSA, `-7` ES256, `-257` RS256; browsers must give the public key of all three in plain form | 5.4, 5.2.1.1 |
| Attestation | `none`; no rule here depends on the maker of a device | 5.4.7, 13.4.4 |
| Signature counter | both 0: fine. Otherwise it must grow; if not, `401` and a log entry, and the passkey still exists. The spec leaves this to us | 6.1.1, 7.2 |
| Backup flags | BS without BE is refused; BE must not change; "synced" is shown | 7.1, 7.2, 6.1.3 |
| `crossOrigin: true`, any `topOrigin` | refused; we are never in a frame | 7.1, 7.2 |
| Credential id | at most 1023 bytes, unique over all users; existing ones go into `excludeCredentials` | 7.1, 13.4.6 |

**Challenges** need no table that a stranger can fill. A challenge is `16 random bytes | issue time | HMAC-SHA256(key, purpose | session digest or empty | random | time)`; the key is random per start and the time is
monotonic. It is valid for 5 minutes (15.1, 13.4.3) for one purpose (`login`, `register`, `verify`) and, except for `login`, one session. Asking for one stores nothing.

- **Used once:** when all checks of an answer have passed (for a registration, which has no signature: when it is accepted), the challenge goes into a used set, in one step and before the transaction, until it expires.
- **Each user has a share of 16 places,** and an answer that gets this far always has a user. 64 users times 16 is the size of the set, 1024, so nobody can fill it for others; #884 pins that product. A full share is
  `429 too_many_attempts` for that user, for at most 5 minutes. A refused answer takes no place. A restart makes all old challenges invalid.

**Login.** `Origin`, TLS rule, 8 slots, one login at a time per peer and 2 s for the body apply as in ADR 0009 section 5.1; no Argon2 is run. **Every** refusal of an answer is the same `401`. One transaction checks that the passkey
exists and the user is active, stores counter and last use, and inserts the session.

**Throttle.** A signature cannot be guessed, so the count only slows floods. No rule reads or writes the counters of a name or the global one.

| peer key (ADR 0009 section 5.3, ADR 0015 section 4) | refused passkey login or check | is a passkey refused for the count? |
|---|---|---|
| a direct address: IPv4, IPv6 /64, full tailnet address | one failure of that peer | yes, at 20 in 15 minutes, before the body is read (`429`), as for passwords |
| the proxy listener's key; loopback | not counted, because many people share the key | never |

So a stranger can use up only the address he comes from. **Residual:** people who share a direct address (a Docker gateway, a reverse proxy that is not in `api.trusted_proxies`) share its 20 failures, as with passwords today. Behind the
proxy listener a stranger can only get in with funnel in `full`; there he can hold the one login at a time, so new logins may get `503` for as long as he keeps
sending (ADR 0015 R10; the same as with passwords). Nothing stays locked when he stops, and open logins go on.

**Routes** (under `/api/v1`, body at most 8 KiB). All answer `409 passkeys_off` without the setting, except the list, rename and removal.

| route | body | answer | own errors |
|---|---|---|---|
| `POST /session/passkey/options` | | login options, the same for everybody | |
| `POST /session/passkey` | the browser's answer | as the password login | `401`, `429`, `503` |
| `POST /session/verify/options` | | options with this user's ids | `409 no_passkey` |
| `GET /me/passkeys` | | id, name, synced, for the current name or not, created, last use; password on or off | |
| `POST /me/passkeys/options` (fresh check) | | registration options | `409 passkey_limit` (10) |
| `POST /me/passkeys` (fresh check) | `{"name","answer"}` | `201` with the passkey | `409 passkey_limit`; `422 invalid_name`, `422 invalid_passkey` (every failed check, a known credential id too); `429 too_many_changes` |
| `PATCH /me/passkeys/{id}` | `{"name"}` | `200` | `404`, `422 invalid_name` |
| `DELETE /me/passkeys/{id}` (fresh check) | | `204` | `404`, `409 last_passkey` |
| `PUT /me/password-login` (fresh check **by passkey**) | `{"enabled":false}`; `true` is `400` | as `/me/password`: `200`, bootstrap body, new cookie, fresh token | `409 passkeys_needed` |

Names have 1 to 64 characters without control characters.

- **Password off** needs two passkeys for the current name that were **each used once** (a registration alone is not signed, so it does not prove that the passkey works).
  The stored hash is replaced by the hash of a random secret, so the old password is gone. The login then answers as for a wrong password, at the same cost.
- **While it is off,** the last passkey for the current name cannot be removed. **On again:** set a new password (`/me/password`) after a fresh check by passkey; or an admin's new password; or `user passwd`.
- **Lost device:** remove its passkey; its logins end too. If it was the only way in: an admin or the command line.

## 8. Passkey code: options

| | webauthn-rs 0.6.3 | passki 0.5.1 | webauthn_rp 0.3.0 | passkey-rs 0.6 | **own checks on `aws-lc-rs`** |
|---|---|---|---|---|---|
| released, downloads in 90 days | 2026-12-10, 5.3 million | 2026-12-13, 8,100 | 2025-04-03, 55,000 | 2026-10-01, 0.7 million | |
| licence | MPL-2.0, **not** in our `deny.toml` list | Apache-2.0 | MIT or Apache-2.0 | MIT or Apache-2.0 | |
| new crates | many: its core names 17, one of them `crypto-glue` with 39 (AES, RSA, P-521, a second Argon2) | few: `ciborium`, `x509-cert` and theirs, with its `aws-lc-rs` feature | `p256` 0.13, `p384`, `rsa` 0.9, `ed25519-dalek` | `ciborium`, `coset` | **none** |
| OpenSSL | no (since 0.6.0, RustCrypto) | no | no | no | no |
| login without a user name | only with the preview feature `conditional-ui` | not checked | not checked | n/a | yes |
| remarks | the most used one | new, one author | `rsa` 0.9 has RUSTSEC-2023-0071 (fixed in 0.10), so `cargo deny` fails | the device's side, not the server's | estimated 400 lines that we must get right |

Not verified for the four: use of `unsafe`, and exact numbers of new crates (both need the sources or a build).

**Recommendation: own checks.** The hard parts are not needed: with attestation `none` nothing in the attestation is trusted, and the browser gives the authenticator data and the public key
(SubjectPublicKeyInfo) in plain form, so **no CBOR is parsed** (5.2.1.1). What is left is a fixed binary header of 37 bytes, a small JSON, comparisons, and one signature check by `aws-lc-rs`.
Its documentation (docs.rs, 1.20.0; we have 1.19.0) takes this key format for RSA; for P-256 and Ed25519 it names the raw key, so a fixed prefix (RFC 5480, RFC 8410) is compared and cut off. `cli`, `dahua` and `baichuan` already use that crate directly; `api` would be the fourth.

SEC-7 says "never hand-roll" cryptography. No primitive is written here, but the order of checks is security code, so the owner decided: **approved on 2026-12-29, as an exception to SEC-7 for this check only.** Conditions: one module without I/O, in the
order of [WebAuthn] 7.1 and 7.2 with the step in a comment; the specification's own test vectors (16.2 to 16.6, 16.10, 16.11; those without the UV bit run with that one check off, and are refused with it on); one changed field per refusal, by name: wrong `type`, wrong `rpIdHash`, UP missing, UV missing, RSA under 2048 bits, **another user's valid passkey in a
fresh check**; the algorithm comes from the stored key, never from the request; a property test on random and truncated input. The registration takes the browser's word for the key; that is as good as the rest of that page, and a wrong key only gives a passkey that does not work.
The library that was not chosen: webauthn-rs, with an MPL-2.0 exception and its feature `conditional-ui`.

## 9. Change log (#886)

> Amended by ADR 0022 (#948): two more actions, "right given" and "right taken"; the bound per user and day becomes 1021 rows (ADR 0022 section 4).

- **Table `auth_log`:** time, who (user id and name, or `host`), action, whom (id and name), object, and for merged rows a count and the time of the last one. Names are copied, because users can be deleted.
  Object is a key id and name, a passkey name or the new role. Never a secret, hash, credential id or address.
- **Actions that give access:** user added, enabled, promoted; key created; passkey added. **All others:** user disabled, demoted, deleted; password set by an admin or `host`, changed by the user, switched off; key revoked; passkey
  removed, counter refused; logins ended by an admin or `host`, only if one did end. Not in it: logins, ending own logins, renames.
- **Order:** the entry is written in the transaction of the change, after it. If that fails, the change is rolled back and the answer is `503`. The command line uses the same index functions.
- **Bound:** 10,000 rows; the oldest go in the same transaction. **Limits per acting user, admins too, all sessions together, in any 24 hours:**
  - After **100** actions that give access, the next is `429 too_many_changes`.
  - The others are **never refused**. They have **100** rows of their own. After that, a further one only raises the count of a merged row: one per action **and target** for password set, disabled, demoted and
    deleted, so the target is always named; one per action for the other six. "Password changed" and "logins ended" for the same person are merged from the first repeat on.
  - A merged row takes events for 24 h from its first one; then a new row starts. Rows are shown, and removed, in the order of their last event.
  - Counted per user and day: 100 + 100 + 6 + 4 for each target. Targets are at most the 63 other users and the 100 that this user can add, so 4 x 163 = 652, together **858** (each user that others add meanwhile: 4 more). A full log lasts 11 days against
    that. A copied cookie alone can only end logins and revoke keys: 102 rows a day, 98 days.
  - The limits do not apply to `host`. **Residual:** an admin who passes fresh checks can create users and act as each of them. 64 users could write over 50,000 rows a day and so wash out the log within hours. That needs
    the password or passkey of an admin, not only a cookie. A merged row does not name the key or passkey; the service log has every single change with its target and object.
- **Reading:** `GET /api/v1/auth-log`, admins, last event first, `limit` and `cursor`. No route changes or deletes entries. A person with access to the file can.
- Until #886, changes are logged as today (ADR 0009 section 9). #923 already gives every index function an "actor" argument, so #886 only adds the write.

## 10. Threats

Attackers who are already in the home network are out of scope (owner, 2026-12-22). In scope is what the internet can reach: the tailnet, and in mode `full` a public address or funnel. Without a login that is the login
route, the two passkey login routes, health and the pages.

| threat | what stops it | what remains |
|---|---|---|
| Password was known to someone | a new password ends all logins; passkeys and keys are listed with their dates and can be removed in the same step (section 4) | a passkey or key the person decides to keep |
| Stolen cookie with a long life | `HttpOnly`, `Secure`, `__Host-`; no user, key, passkey or password without the fresh token, which only the user's own password or passkey gives; "my devices" shows and ends it; password change ends it | the thief sees video for as long as he uses it, if nobody looks at the list |
| Unlocked device | the owner accepted this; "log out" from another device, about 2 s | everything that needs no fresh check, until then |
| Stolen API key | permissions, cameras, end date, last use, revoke; no user or key routes | its rights until revoked; host keys never end by themselves |
| Hostile text in an admin's browser | names are from fixed lists or without control characters and shown as text; CSP of ADR 0010 | a script in our page could act during the 10 minutes |
| Password guessing | throttle of ADR 0009, also for the fresh check | a name can be locked from outside; passkeys and open logins still work |
| Two admins at once | one transaction with both checks (section 4) | an admin can take over another one by setting a password; it is logged |
| Everyone locked out | `user passwd`, `user add`, `user enable` on the host, while the service runs. `user passwd` also unlocks the name within about 2 s | needs access to the host. Until #878 a name locked by the throttle needs 15 minutes or a restart; so does a full peer key, always |
| Name of the service lost or taken over | the old passkeys do not work elsewhere | a new owner of the name could ask for them, but not replay them here |
| Restored old index | the restore deletes sessions and lists what comes back (section 11) | what the operator confirms |

## 11. Index changes

> Amended by ADR 0022 (#948): a column `users.control_cameras`; permission bit 32, so the CHECK goes up to 63; `state diff` also lists who gets the right back from a snapshot (ADR 0022 section 4).

ADR 0005's scheme; numbers are given at merge. Each ticket brings its own step. All new tables are `STRICT`.
Triggers on `auth_generation`: insert and delete of `passkeys`, but no update of it, or each passkey login (counter, last use) would wake all streams; none on `auth_log`. The rebuild of `api_tokens` drops its three triggers and
makes them again, the update one for `revoked, digest, owner_kind, user_id, permissions, all_cameras, expires_at_ms`, not for `last_used_at_ms`; `api_token_cameras` gets insert and delete.

| ticket | change |
|---|---|
| #877 | none |
| #878 | `sessions` + `public_id TEXT CHECK (length(public_id) = 16)` with a unique index, + `device TEXT CHECK (length(device) BETWEEN 1 AND 40)`. Existing rows: `lower(hex(randomblob(8)))`; device `NULL` = unknown |
| #923 (first part of #879) | `users` + `must_change_password INTEGER NOT NULL DEFAULT 0 CHECK (.. IN (0,1))` |
| #882 | `api_tokens` rebuilt: `role` goes; + `owner_kind INTEGER NOT NULL CHECK (owner_kind IN (1,2))` (1 host, 2 user), `user_id INTEGER REFERENCES users(id) ON DELETE CASCADE`, `CHECK ((owner_kind = 1) = (user_id IS NULL))`, `permissions INTEGER NOT NULL CHECK (permissions BETWEEN 1 AND 31)`, `all_cameras INTEGER NOT NULL CHECK (.. IN (0,1))`, `expires_at_ms INTEGER`. New `api_token_cameras(token_id, camera_id)`, both `ON DELETE CASCADE`, primary key on both. Copied: host, role 1 to 15, role 2 to 31, all cameras |
| #884 | `users` + `password_login INTEGER NOT NULL DEFAULT 1 CHECK (.. IN (0,1))`, `webauthn_handle BLOB CHECK (length(..) = 64)`; `passkeys(id, user_id, credential_id UNIQUE 1..1023 bytes, public_key 1..1024 bytes, alg IN (-8,-7,-257), sign_count, backup_eligible, rp_id, name, created_at_ms, last_used_at_ms)`; `sessions` + `passkey_id REFERENCES passkeys(id) ON DELETE CASCADE` (`NULL` = password) |
| #886 | `auth_log(id AUTOINCREMENT, at_ms, actor_kind, actor_id, actor_name, action, target_id, target_name, object, n, last_at_ms)`, indexes on `(actor_id, at_ms)` and `(last_at_ms)` |

Permission bits: 1 `live`, 2 `recordings`, 4 `events`, 8 `storage`, 16 `manage_cameras`. The rebuild has no default for `owner_kind`, `permissions` or `all_cameras`, so an insert that forgets them fails. #882 checks that no
camera writer uses `REPLACE`, which would delete the lists. No column holds a secret; the schema test covers the new tables.

**Going back to the previous version.** After #877: start it, once the config holds no value it refuses (section 1). After any later step the old program refuses the file (`SchemaTooNew`), so it needs the snapshot
from before the update (ADR 0013). A snapshot brings back more than people expect:

| comes back | what is done |
|---|---|
| ended logins, now with up to 400 days | `state restore` deletes **all** sessions of the restored index; one more login per device |
| revoked or deleted keys, removed passkeys (the lost phone), disabled or deleted users, old roles, old passwords | `state diff` lists each by name; `state restore` prints the same list and needs the operator's confirmation of it (its digest, ADR 0013) |

These commands do not exist yet, and no ticket has them (see "Downstream tasks"). Until then `docs/deploy.md` gives the steps by hand, before the restored service starts: `user passwd` for every user
(it ends their sessions too). From #878 on: `user logout --all`, and `user passwd` for every user whose password changed since the snapshot, or for all if that is not known; else a leaked old password works again. Then go through `user list` and `token list`, and through each user's passkeys once #884 is in.

## Consequences

- Easier: one login per browser; admins need no shell; a key for one camera is possible; the command line works during service.
- Harder: every new route must state three more things; the passkey name is a setting that must not change; some security code is ours.

## Open risks

1. Not verified: that Safari keeps a server-set cookie for 400 days (WebKit's page names a 7-day limit for cookies made by scripts, not for these); certificate warnings and passkeys; that the hyphens
   of section 4 paste well on phones; how each password manager sets the UV bit. #885's checks by hand cover the last ones.
2. The 1 s poll needs a second read-only handle in `serve` for the first time. If it cannot open, streams end within 30 to 35 s and `serve` logs it.

## Owner actions

1. **Passkey code** (section 8): **approved by the owner on 2026-12-29**, as an exception to SEC-7 for this check only. Own checks on `aws-lc-rs`, no new crate, `aws-lc-rs` 1.19 (features as in `wardenlens-dahua`) as a direct dependency of `wardenlens-api`.
   It no longer blocks #884 and #885. #886 is blocked by #884 only through its ticket; its other parts are free.
2. After #877: if the live config sets `auth.session_idle_secs` or `auth.session_absolute_secs`, start the new version **once with the old lines**, then remove them to get the 400 days. That
   first start deletes the sessions that had already ended under them.
3. Before #885: choose the one name for passkeys and set `auth.passkey_origin`.

## Downstream tasks

| ticket | sections | change to the ticket |
|---|---|---|
| #877 | 1, 2 (role change), 11 | needs nothing else and no migration. The role change ends logins from here on. `docs/deploy.md`: lifetimes, explicit values, going back and restoring by hand |
| #878 | 2, 3, 11 | + the 1 s poll, the unlock of a changed name, `user logout`, the admin route (it needs no other `/users` route) |
| #923 (first part of #879) | 2, 4, 11 | the store and the command line: actor argument, second check in the transaction, last active admin, `must_change_password`, generated password, `user enable`, `--force` (refused without it: exit code 5), rescue commands in `docs/deploy.md`. A token as the actor is always refused; the store refuses every change of an admin's session to its own user (`own_account`) |
| #879 | 2, 4, 5, 11 | + fresh check, `while_must_change`, `POST /me/password`, `/users/{id}/access`, `GET /me/keys` and `/me/passkeys` (empty lists), the `401` that keeps the cookie |
| #881, then #880 | 4, 5 | #881 is the page only. #880 is blocked by it, or new users would have no page to change their password |
| #882 | 6, 11 | + the command line, `owner_kind`, shared principal, `CameraScope`; `--revoke-keys` and `revoke_keys` start to act; fills the key lists |
| #883 | 6 | keys of a disabled user come back when the user is enabled |
| #884 | 5, 7, 8, 11 | + the two-user test, the throttle table, the share of 16; `remove_passkeys` starts to act; fills the passkey lists; `passkey_id` of a new session; two requests at once |
| #885 | 7 | + name and certificate in `docs/deploy.md`; checks the unverified points of Open risk 1 |
| #886 | 9, 11 | + the limits per acting user, merged rows |
| #569 | 4 | without `user`, `token` and `auth` |
| new ticket: `wardenlens state` commands | 11 | ADR 0013 Decision 8 gives them to "the `state` tasks", but no such ticket was found; #329 has only the compose files and the runbook |
