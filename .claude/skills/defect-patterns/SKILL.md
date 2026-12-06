---
name: defect-patterns
description: Defect classes the verifiers found here, with rule, example, self-test. Use before DONE
---

# Defect patterns (learned from verification rounds)

Most entries cost at least one extra review round. Before reporting `DONE`, walk the **checklist**
at the end against your diff and write the listed self-test for every pattern your change touches.
Ordered by recurrence. `docs/CODING_GUIDELINES.md` is the binding rule set; this is the field guide.
Keep it current with `/retro`; keep it near 200 lines (a pattern the tooling has prevented for 5+
PRs shrinks to one line). `rN` is the round in which a finding was **found**; the fix lands in round
N+1.

## P1. Silent loss or overwrite ("nothing is dropped silently")
- **Rule.** When several inputs feed one key space, check uniqueness over the **union** and refuse a
  duplicate with a typed error; never rely on an upsert. Give generated ids their own reserved
  namespace (`import-json-N`).
- **Rule.** Every input key is either imported exactly once or **reported by name** (unknown,
  shadowed, empty, too long, refused). A mapper runs the sink's own validator and never emits a
  value the sink refuses later. Report the key that actually failed (`password`, not `login`).
- **Example.** #74 (PR #97) r1-r4: ordinal ids collided across files, `name` and `display_name`
  overwrote each other. #43 r2-r3: NBSP names dropped.
- **Self-test.** Enumerate every key of a hostile fixture and assert each is imported or reported; a
  cross-source collision test, including a real id that looks generated; every emitted value is
  accepted by the sink.

## P2. Destructive actions that do not achieve their goal
- **Rule.** Delete, evict or overwrite only when that **restores a reachable goal**: target if
  reachable, else floor; if even the floor is unreachable, delete only what an **explicit absolute
  safety level** demands (#44: rolling-buffer budget and emergency reserve, the "never ENOSPC"
  invariant), else delete nothing and report. Apply it symmetrically to every tier or side.
- **Rule.** Hold steady state with an **absolute** level, not a per-tick relative amount (it drifts
  a granule per tick and drains everything). Every "never" sentence in the ticket is an invariant;
  check a fixed budget cannot violate it (for example through foreign data growth).
- **Example.** #44 (PR #101) r1-r4: archive wiped for an unreachable floor; a fixed budget left hot
  video at 0 B free.
- **Self-test.** A proptest of **minimality** (without the last delete the goal is not met); no
  delete unless the end state meets its floor; a **multi-tick** simulation (50-100 ticks) with
  foreign growth.

## P3. Touching what is not yours (foreign files, sidecars, recovery)
- **Rule.** Before any write-capable operation (read-write open, pragma, `CREATE`, SQLite
  hot-journal or WAL recovery), prove identity **read-only**: exact schema (every `sqlite_master`
  row), version and a keycheck under the supplied key, by an immutable probe. Cover **every entry
  point** (`open`, `create`, `rekey`, the empty-file path) and every sidecar (`-wal`, `-journal`).
- **Rule.** A hot `-journal` may mean a torn main file (crash mid-rekey): identify a **private
  rolled-back copy** (#104 r3) via the verified descriptor in a 0700 scratch dir (`create_new` 0600,
  size cap, removed on every return path); refuse a journal with a super-journal pointer.
- **Rule.** Every open of a discovered path (sidecar, walk entry, path named inside a file) uses
  `O_NOFOLLOW | O_NONBLOCK`, rejects a non-regular `symlink_metadata` first and re-checks `is_file`
  on the descriptor; libraries never open such paths themselves (#104 FIFO hangs).
- **Rule.** Separate "foreign" from "mine, mid-write or crashed": wait for a live writer up to the
  busy timeout, let a proven own file recover, else a distinct typed error. Never return an error
  whose obvious fix destroys data.
- **Self-test.** Per entry point: a foreign WAL database, a database with a `meta` table, a leftover
  `-wal` and a hot `-journal`, each asserting main file, sidecar and directory listing are
  **byte-identical**; an own vault after a crash mid-write and mid-rekey. **TEST-5:** channel or
  barrier, never `sleep`.

## P4. Panics and blow-ups on untrusted bytes
- **Rule.** A byte-length check followed by `str` slicing (`split_at`, `[a..b]`) panics on multibyte
  input: check ASCII first or use `.get(a..b)`. `clippy::string_slice` misses `split_at`, so grep
  the diff for it.
- **Rule.** Stream, do not collect every match (#54: 22 MB on 8 MiB). One source of truth for
  enumerations shared by a parser and a writer.
- **Rule.** A line-oriented input contract (stdin, key files) is a table of forms (no newline, LF,
  CRLF, blank line, one line too few or many), each a test row (#94).
- **Self-test.** A proptest building **well-formed** inputs with arbitrary (multibyte) characters in
  each component; truncation sweeps over every prefix length.

## P5. Time, clocks and hostile timestamps
- **Rule.** Measure timeouts, deadlines and backoff on a **monotonic** clock; wall-clock step
  heuristics create stalls. Never store a *clamped* value as "the last good" one (`last_good_step`).
  A hostile source can freeze or reverse its clock: bound the result in a second dimension (wall
  clock, bytes) and amend the ADR (#103).
- **Self-test.** A proptest over cadences and failure latencies from 1 ms to 60 s asserting
  liveness.

## P6. Error typing that lies (promoted to ERR-6)
- **Rule.** ERR-6: a variant and its message name the observed cause; after mixed evidence return a
  variant that says so and tells the operator what to do; map only specific `io::ErrorKind`s or
  SQLite codes; one counter and message per failure kind (#60); a pair of fields that can hold an
  impossible state is one enum (TYPE-1).
- **Example.** #74 r3-r4: a foreign non-empty file reported as `AlreadyInitialized`. #60 r1: store
  failures logged as "authentication failed". #260 (PR #261) r3: an unconfirmed damage verdict
  reported as a read failure.
- **Self-test.** One test per error variant the new code can return (`grep` each in the tests; an
  untested variant is a finding). A give-up path asserts the variant and message name the next step.

## P7. Tests that cannot fail (promoted to TEST-8)
- **Rule.** TEST-8: compute expected values independently, make generators reach the target branch,
  mutation-check, never depend on timing. Fix doc comments when behaviour changes. Caps are tested
  at -1, exact and +1.
- **Example.** #45 r1: a proptest true by construction. #60 r2: slot-wait test passed with the
  layers swapped. #104 r4: a kept test relied on a thread winning a race. #260 r1, r3: new branches
  no test killed.
- **Self-test.** Mutation-check every new branch, loop or guard (mutants listed in TEST-8) and name
  the test that kills each; a mutant nobody kills is a finding. Ask of each assertion: "would it
  fail if the function returned a constant or its input?" Count how often each proptest hits its
  target branch.

## P8. Missing acceptance criteria and spec drift
- **Rule.** Read the **whole** ticket: "Amended by ADR ..." sections override the text above them
  and are in scope (#45 r1). Rustdoc lists **every** category the code can produce.
- **Rule.** A deviation from the ADR or brief goes under NOTES FOR VERIFIERS with the reason;
  verifiers block a silent one. A fix round that changes the design updates the ADR and rustdoc in
  the **same** round. A process or gate change goes into `docs/WORKFLOW.md`, not only a skill.
- **Example.** #74 r3: rustdoc missed two categories. #104 r3: the ADR described round-2 behaviour.
  #107 r2: a skill contradicted WORKFLOW.md.
- **Self-test.** List each acceptance criterion with its test name or file evidence (the CRITERIA
  block); a criterion with no evidence is unmet.

## P9. Workflow traps (controller and implementer; the gate and CI catch these)
- **Tests and CI:** run `cargo fmt --all` on copied adversary tests; give a new `Policy` field a
  neutral value. The controller dismisses CodeQL alerts on synthetic test keys with a reason; a
  non-test alert is a security finding.
- **Guard hook:** it cannot resolve git after `cd $VAR` or a relative `cd` (use `git -C /abs`); text
  with the merge command lacking `--match-head-commit` is blocked even in a heredoc. These notes are
  for prose, never for getting past the guard.
- **Push:** gate then push with `&&`, never `;` (#75). CI's shellcheck has no `-x` (#117): run the
  `ci.yml` line too. Scratch git uses `git -C <abs temp path>` (#117 r1).
- **Verdicts and merges:** record all three before `verify carry`. Commit rework apart from merges
  of main. Resolving a conflict reruns all three verifiers; trial-merge parallel PRs (union of `pub
  mod` lines). `verify carry` accepts only `crates/*/tests/**` and `scripts/tests/**`; read kept
  tests for sleeps or races (#116).

## P10. A rule that must hold everywhere, enforced in only some places (promoted to SEC-10)
- **Rule.** SEC-10: one choke point; a pass-list where the good set can be listed (exact match over
  every rendering otherwise); every entry point tested; one shared predicate for components that
  must agree. A shape heuristic is only a secondary layer (soft lint, ADR 0006 §7); never answer a
  finding by growing it. Know how the framework applies a layer: wrap the finished axum router, not
  each route.
- **Example.** #94 r1-r3: a refusal lived only in `Env::paths()`. #60 r1: `Router::layer` gave each
  route its own pool of 64. #117 r1-r5: hooks printed raw ref names. #43 r1-r3: `RtspPath`
  credentials leaked via `Debug`. #32 r1-r5: a denylist guard re-found each round until it became a
  soft lint.
- **Self-test.** Loop over **every** entry point (each subcommand, route, method, error kind, input
  form, one that matches nothing); assert `shared_set(a) == shared_set(b)` for two components; for
  every type holding a camera URL, RTSP path or credential, assert the raw value never appears in
  `Debug` or `Display`.

## P11. An open-ended input space fixed one instance per round (promoted to TEST-9)
- **Rule.** TEST-9: write the full enumeration and a table test before fixing, and check any "skip
  what is already handled" proof in both directions (within SEC-2/SEC-3). Its config clauses apply:
  close unwanted sources, read the view with the guarded call's own env, cwd and builder, use
  NUL-delimited `git config -l -z` for allow-on-match, run the guard before the call it guards, show
  the audit grep in the PR.
- **Example.** #117 r1-r5: one more kind of path a push publishes per round. #43 r2-r4: display-name
  spellings one at a time. #128 r1-r4: config sources, one per round. #252 r2-r3: the audit grep
  missed `recv_timeout`.
- **Self-test.** One row per element of the written enumeration, failing before the fix. For each
  form git, JSON, percent-encoding or Unicode allows, is there a row? For each optimisation, is
  there a row where the skipped case is the bad one?

## P12. Integrity of a reviewed file proven by a heuristic (SEC-11)
- **Rule.** SEC-11: pin sha256(A) and sha256(B), or require B == A; never a normaliser, diff filter
  or allow-list. A changed pin needs a full `diff -u` review. Every file under
  `scripts/hooks-staged/` (minus README and pin file) is byte-identical to its `.githooks/`
  counterpart or has both hashes pinned and matching; a file with neither, a stray pin, or a
  malformed, duplicate or unknown-key pin line fails. Changing any pinned file, the pin file,
  `hook-pairing.sh`, `hooks-staged.test.sh` or the `scripts/gate` line is a privilege change.
- **Example.** #128 (PR #256) r1-r5: relaxed `refuse "`, a greedy regex, a hash over only `-`/`+`
  lines (the brief prescribed it), until r5 pinned raw sha256; pre-commit unpinned until #268 (PR
  #296).
- **Self-test.** A one-byte change, a moved block and an inserted line each fail the check; a change
  to the checking code triggers the review.

## P13. Confirming a racy verdict without a fingerprint
- **Rule.** A retry counts only if a real fingerprint is unchanged across the judgement: (dev, ino,
  size, mtime_ns, ctime_ns) for every file whose content is read; every sidecar's presence; (dev,
  ino) only for files every reader writes (the `-shm`, #261). `Fingerprint`
  (`crates/wardenlens-index/src/open.rs`) also reads the main file's change counter (header bytes
  24..28), but in WAL mode it does not move per commit, so it is no evidence of a change (the index
  runs in WAL mode). Presence alone misses an open-modify-close cycle. State the residual: a
  same-size write within the timestamp granularity. Prefer the consumer's own lock.
- **Example.** #260 (PR #261) r2: presence-only change detection failed the churn test 4 of 6 runs.
- **Self-test.** A create-write-delete cycle between two observations resets the confirmation.

## Checklist (run before reporting DONE)
1. **P8:** ticket reread, amendments included; every criterion maps to a named test?**P1:** each
   input key imported or reported? Uniqueness over the union?
2. **P2:** each delete restores a reachable, absolute goal? Every "never" invariant tested over many
   ticks?
3. **P3:** foreign identity proven read-only first, all entry points and sidecars tried, own-file
   recovery intact?**P4:** any slicing of untrusted bytes, anything unbounded collected? Proptest
   generates well-formed input with hostile components?
4. **P5:** each timeout monotonic? Does a clamp leak into stored state?
5. **P6 (ERR-6):** every new error variant tested and named for the observed cause? No
   `unwrap_or`/`is_err` collapsing an I/O error?
6. **P7:** every applicable mutant of each new branch, loop or guard killed by a named test?
   Assertions independent of the code? Boundaries at -1, exact, +1?
7. **P10:** each policy at one choke point, by pass-list or exact match, tested over every entry
   point, shared predicate for components that must agree?
8. **P11:** open input space enumerated and table-tested; skip-optimisations proven both ways; all
   config and env sources listed?
9. **P12/P13:** reviewed enforcement file pinned by sha256, not filtered? Retried verdict compares a
   full fingerprint?
10. **ARCH-7:** nothing about one site's cameras hardcoded? Site facts come from registry, config or
   vault.Deviations, assumptions and anything undone listed in NOTES FOR VERIFIERS?

Last retro: 2026-11-28, PRs #254, #256, #261 (retro #265); earlier 2026-11-25, PRs #71, #122, #125,
#127 (retro #130). P10 recurred; P12 is new (promoted to SEC-11); P6 is ERR-6; P7 and P11 recurred.
