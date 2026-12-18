# Staged git hooks (for the owner to install)

`.githooks/**` is a locked path: agents cannot write it. These two files are the intended new content of
`.githooks/pre-commit` and `.githooks/pre-push` for ADR 0006 section 9 (ticket #117). Nothing here is active until the
owner copies them in.

## What they add

- `pre-commit` runs `wardenlens vault scan --default-paths --staged`: the staged blobs (read from the index, not the working
  tree, binary blobs included) and their paths.
- `pre-push` runs, for every ref update it receives,
  `wardenlens vault scan --default-paths --range=<remote_sha>..<local_sha> --remote=<remote name> --ref=<ref> ...`
  (an all-zero remote sha is a new branch). That covers the blobs that are new to the remote, the full path of every entry
  of every new tree (a walk from the root tree of every new commit and from every tree a tag or the range end points at,
  descending into every entry, old subtrees included, with a visited set of full path and tree id, an explicit stack and fail-closed limits; so a renamed or copied directory, a renamed unchanged file, a second path
  of one blob, an empty directory and a value spelled across a `/` are found), the raw commit and tag objects (every header,
  `mergetag` included, and the message) and the ref names. Every ref of the push goes to each scan with `--ref=<ref>`, the
  remote ones first in input order, then the local ones; the scanner reports a name with a hit as `ref:<index>` (its
  position in that list, so the index of an update is that of its remote ref) and the hook's refusal never prints a ref
  name. "New to the remote" is computed against `--remotes=<destination>` only.
- The scanner is the **fixed installed binary** `$HOME/.cargo/bin/wardenlens`. There is no `WARDENLENS_BIN` override and
  a binary built from the working tree is never used (a hook that runs the code it checks can be edited out of the way
  by the change it checks).
- The vault and key are the **fixed default paths**. The hooks unset `WARDENLENS_VAULT`, `WARDENLENS_VAULT_KEY_FILE`,
  `WARDENLENS_VAULT_KEY`, `XDG_DATA_HOME` and `XDG_CONFIG_HOME` for the scanner and pass `--default-paths`, so a variable
  set for one `git commit` or `git push` cannot point the hook at an empty vault.
- No vault file: `vault scan: SKIPPED (no vault at <path>)` (once per push), and the commit or push goes on. With
  `WARDENLENS_REQUIRE_VAULT=1` in the environment it fails instead (put it in the shell profile of the development
  machine). A vault but no installed scanner, a hit (exit 1) or a scan that could not run (exit 2) always refuses.
- Minimum git: **2.44** for a **partial clone**. The scanner sets `GIT_NO_LAZY_FETCH=1` on every git call so that a missing
  object fails the scan instead of being fetched over the network (and written to disk); git before 2.44 ignores it. So the
  scanner checks `git version` and, with an older git, **refuses a partial clone** (`extensions.partialclone` or a
  `remote.*.promisor` setting) with exit 2 and an "upgrade git" message. A full repository is scanned with any git.
- `GITHUB_ACTIONS` is never consulted: with a vault present a scan is never skipped.

## `pre-push`: the combined form

`scripts/hooks-staged/pre-push` is the **complete** new hook: the existing `.githooks/pre-push` with lines added and none
removed, except the detail of each refusal. Every existing refusal (main, tags, deletions, unknown remote state, force
pushes, workflow changes) keeps its message and its condition, but it now ends with `ref:<index>` where it printed the ref
name (or, for a workflow change, the first workflow path): a name can hold a value, and a refusal must never print one. The vault scan runs **first**, over every ref update, before the policy loop, so that no refusal can print a
ref name or a workflow path that holds a value (the scan refuses as `ref:<index>`). The additions are:

1. a comment block describing the scan (after the exceptions list);
2. after `refuse()`: the variables `remote` (the hook's `$1`), `vault_db`, `vault_bin`, `vault_noted`, and the function
   `vault_scan_push LSHA RSHA IDX` (IDX is the update's position in the push, 0-based, never a name);
3. lines around the `while read` loop that collect the updates and ref names, then scan every update before the policy
   loop runs (the policy loop is the original loop body, unchanged).

The test pins EVERY staged file by RAW sha256 (no normalisation, one code path, `hook_staged_gap` in
`scripts/tests/lib/hook-pairing.sh`). The set is the listing of this directory minus `README.md` and `REVIEWED_DIFF` (the
exclusion list is in the checking code). A file F passes only if it is byte-identical to `.githooks/F`, or
`REVIEWED_DIFF` has a line `F INSTALLED_SHA256=<hex> STAGED_SHA256=<hex>` whose values both match the raw sha256 of
`.githooks/F` and of the staged F. An unpinned file, a file with no installed counterpart, a pin for an absent file and a
malformed, duplicate or unknown-key pin line all fail; so do a moved block, an added line (an inserted `exit 0` included)
and a one-byte edit. Changing any pin needs a verifier review of the full `scripts/tests/lib/hook-pairing.sh --show [FILE]`
output (a `diff -u` with context; a hook change is a privilege change); `--sha` prints a line to pin for every file that is not byte-identical. Once the owner has
installed a staged hook the files are identical and its pin is stale: the check still passes (it notes the stale pin on
stderr). Symlinks, names outside `[A-Za-z0-9._-]` and an excluded name that is not a regular file fail it.

Show the difference with `diff -u .githooks/pre-push scripts/hooks-staged/pre-push` (its only `-` lines are `refuse` calls whose detail changed); the tests
check the pins (`scripts/tests/hooks-staged.test.sh`) and also run every existing `pre-push.test.sh` case against the staged
file.

## `pre-commit`: the combined form

The vault block comes first (it is cheap and decisive); the existing `cargo fmt` and `cargo clippy` lines follow unchanged.

## Install (owner)

```bash
# 1. The scanner, at the fixed path the hooks use (rebuild it after changing the scanner):
cargo install --locked --path crates/wardenlens-cli          # installs $HOME/.cargo/bin/wardenlens

# 2. The hooks, from a checkout that contains this directory (the PR branch or main after the merge):
cp scripts/hooks-staged/pre-commit .githooks/pre-commit
cp scripts/hooks-staged/pre-push   .githooks/pre-push
chmod +x .githooks/pre-commit .githooks/pre-push
git config core.hooksPath .githooks                          # as before

# 3. Optional but recommended, in the shell profile of the development machine:
export WARDENLENS_REQUIRE_VAULT=1

# 4. Check: no output from the diff means the staged copy and the installed hook agree.
diff -u .githooks/pre-push scripts/hooks-staged/pre-push
scripts/gate
```

After step 2 the gate passes whichever you do with these staged copies, and this is tested (the whole
`scripts/tests/hooks-staged.test.sh` and every `scripts/tests/adversarial/hooks-staged*.adv.sh` run on a copy of the tree
with every staged hook installed, and on a copy with the staged directory deleted; both pass). Kept: a byte-identical file
needs no pin, a pin line for it is only noted as stale on stderr, and the behavioural cases run against the installed hook.
Deleted (the whole `scripts/hooks-staged/` directory): the check passes when the directory is missing, the cases that read
staged files are skipped with a note or run against the installed hook, and `scripts/gate` skips the missing staged files.
Deleting only SOME staged files leaves pins that name absent files, and that fails, so delete the pin lines of a deleted
file with it. Remove stale pin lines (or the whole directory) in a later PR.

## `provenance-allowlist.json`: the provenance allow-list (ADR 0014 section 9.3, ticket #366)

The allow-list of exact model ids, their tiers and roles, the per-role minimum tiers, the aliases (`opus`, `sonnet`) and the
owner's GitHub login. It is one strict JSON file (no comments); the gate reads it from main's verified SHA, so a PR cannot
widen its own authority. Widening it is a privilege change: review the full file, and the owner merges.

Its installed path is `.claude/hooks/provenance/allowlist.json` (locked: agents cannot write it). The owner installs it with

```bash
mkdir -p .claude/hooks/provenance && cp scripts/hooks-staged/provenance-allowlist.json .claude/hooks/provenance/allowlist.json
```

and commits it. The owner adds the ids of other vendors' frontier-class models at that point.

In the same commit, delete the `provenance-allowlist.json ... INSTALLED_SHA256=ABSENT ...` line from `REVIEWED_DIFF`: once the file
is installed the pin is moot (the staged and the installed file are byte-identical, and the check only notes it as stale), and a
stale ABSENT line left behind could accept a later deletion of the installed file.

How it is checked: the pairing helper maps this name to the installed path above (`hook_installed_map`). Until it is
installed, its `REVIEWED_DIFF` line is `provenance-allowlist.json INSTALLED_SHA256=ABSENT STAGED_SHA256=<sha256>`: that is
accepted only while nothing exists at the installed path, and the staged bytes must match the sha256. Once any file is
installed there, the pin no longer matches: the staged file must then be byte-identical to the installed one (the normal case
after the owner's `cp`, and the pin is moot, only noted as stale), or pinned afresh with the installed sha256
(`scripts/tests/lib/hook-pairing.sh --sha`). If the owner edits the list while installing, copy the installed file back over the
staged one, or delete the staged file and its pin line.
