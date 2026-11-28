#!/usr/bin/env bash
# Tests for the staged hooks in scripts/hooks-staged/ (waiting for the owner to install them into .githooks/, which
# agents cannot write). Every case is hermetic: HOME is a throwaway directory with a fake scanner at the fixed path
# $HOME/.cargo/bin/wardenlens, so no real vault, key or installed binary is ever touched.
#  1. the staged pre-push passes every existing pre-push test (nothing is weakened);
#  2. every staged file is byte-identical to its installed one or pinned by raw sha256 (hook_staged_gap);
#  3. the vault behaviour of both hooks, with real commits and pushes.
set -uo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
staged=$root/scripts/hooks-staged
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
fail=0
ok()  { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }
check()  { local name=$1; shift; if "$@" >/dev/null 2>&1; then ok "$name"; else bad "$name"; fi; }
checkf() { local name=$1; shift; if "$@" >/dev/null 2>&1; then bad "$name"; else ok "$name"; fi; }

export HOME="$tmp/home"; mkdir -p "$HOME/.cargo/bin" "$HOME/.local/share/wardenlens"
unset WARDENLENS_VAULT WARDENLENS_VAULT_KEY WARDENLENS_VAULT_KEY_FILE WARDENLENS_REQUIRE_VAULT WARDENLENS_BIN GITHUB_ACTIONS
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE WARDENLENS_ALLOW_REWRITE WARDENLENS_ALLOW_WORKFLOWS GIT_CONFIG_PARAMETERS
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null GIT_TERMINAL_PROMPT=0
unset HOOK_PIN_FILE   # the pin checks below must read the committed pin file

# The hooks under test: per file, the staged one while it exists, else the installed one (the owner installed it, or deleted
# the staged copies): every behavioural case below runs against whichever is current, so none depends on the install state.
hs=$tmp/hooksrc; mkdir -p "$hs"
for n in pre-commit pre-push; do
  if [[ -f "$staged/$n" && ! -L "$staged/$n" ]]; then cp "$staged/$n" "$hs/$n"; else cp "$root/.githooks/$n" "$hs/$n"; fi
done
if [[ ! -d "$staged" ]]; then echo "note: scripts/hooks-staged is absent: the installed hooks are tested instead"; fi
staged_present=0; [[ -d "$staged" ]] && staged_present=1
skip() { ok "$1 (skipped: staged dir absent)"; }

# 1 + 2: nothing weakened (no vault in this HOME, so the scan is skipped and the old behaviour is what is tested).
check "the staged pre-push passes every pre-push test" env HOOKS="$hs" "$root/scripts/tests/pre-push.test.sh"
for adv in "$root"/scripts/tests/adversarial/pre-push-*.adv.sh; do
  check "the staged pre-push passes $(basename "$adv")" env HOOKS="$hs" "$adv"
done
# The pin check is a helper shared with the adversarial tests (see scripts/tests/lib/hook-pairing.sh).
# shellcheck disable=SC1091 # sourced helper
source "$root/scripts/tests/lib/hook-pairing.sh"
# ONE check for every staged enforcement file (hook_staged_gap, #268, SEC-10/SEC-11): the set is the listing of
# scripts/hooks-staged/ minus README.md and REVIEWED_DIFF; each file is byte-identical to its installed counterpart or pinned
# by raw sha256 in REVIEWED_DIFF. Mutants live in copies under $tmp only: $tmp/sd (staged side) and $tmp/inst (installed side).
# Every mutant is built from the fixture, never from the live files (they may be identical to the installed ones).
# The fixture (hook_fixture_set) is NON-identical and pinned whatever the install state: $tmp/bsd (staged) and $tmp/binst.
hook_fixture_set "$tmp/bsd" "$tmp/binst"
# shellcheck disable=SC2329 # called through `check`
resetset() {
  rm -rf "$tmp/sd" "$tmp/inst"; mkdir -p "$tmp/sd" "$tmp/inst"
  cp -a "$tmp/bsd/." "$tmp/sd/"; cp -a "$tmp/binst/." "$tmp/inst/"
}
# shellcheck disable=SC2329 # called through `check`
setgap() { hook_staged_gap "$tmp/sd" "$tmp/inst"; }
# shellcheck disable=SC2329 # called through `check`
real_set_passes() { test "$(hook_staged_gap)" -eq 0; }
check "every staged file is byte-identical to its installed one or pinned (the real set)" real_set_passes
# shellcheck disable=SC2329 # called through `check`
copy_set_passes() { resetset; test "$(setgap)" -eq 0; }
check "control: an unmodified copy of the staged set passes" copy_set_passes
# shellcheck disable=SC2329 # called through `check`
list_is() { resetset; : >"$tmp/sd/post-commit"; test "$(hook_staged_list "$tmp/sd" | tr '\n' ' ')" = "post-commit pre-commit pre-push "; }
check "the set is the directory listing minus README.md and REVIEWED_DIFF" list_is
# shellcheck disable=SC2329 # called through `check`
sha_matches_pins() {
  local out names
  out=$("$root/scripts/tests/lib/hook-pairing.sh" --sha 2>/dev/null) || return 1
  names=$(cut -d' ' -f1 <<<"$out")
  # only the pin lines of the NON-identical files are expected; an empty --sha expects no line at all (stale pins are ignored)
  diff <(grep -vE '^(#|$)' "$staged/REVIEWED_DIFF" | awk -v names="$names" 'BEGIN { n = split(names, a, "\n"); for (i = 1; i <= n; i++) if (a[i] != "") w[a[i]] = 1 } ($1 in w)') <(printf '%s' "${out:+$out$'\n'}")
}
if [[ "$staged_present" -eq 1 ]]; then check "the pin lines of the non-identical files are exactly the helper's --sha lines" sha_matches_pins; else skip "the pin lines match --sha"; fi
if [[ "$staged_present" -eq 1 ]]; then
check "--show prints a diff for every pinned file" bash -c "out=\$('$root/scripts/tests/lib/hook-pairing.sh' --show); grep -q '^=== pre-commit\$' <<<\"\$out\" && grep -q '^=== pre-push\$' <<<\"\$out\""
check "--show NAME prints only that file" bash -c "out=\$('$root/scripts/tests/lib/hook-pairing.sh' --show pre-commit); grep -q '^=== pre-commit\$' <<<\"\$out\" && ! grep -q 'pre-push' <<<\"\$out\""
else skip "--show prints a diff for every pinned file"; skip "--show NAME prints only that file"; fi
# shellcheck disable=SC2329 # called through `check`
ins() { resetset; awk -v t="$1" '{ print } /^refuse\(\) \{/ { print t }' "$tmp/bsd/pre-push" >"$tmp/sd/pre-push"; test "$(setgap)" -gt 0; }
check "the pinned diff rejects an inserted line that disables a refusal (function keyword)" ins 'function refuse { exit 0; }'
check "the pinned diff rejects an inserted line that overrides is_zero" ins 'is_zero() { false; }'
# shellcheck disable=SC2329 # called through `check`
pin_missing() { resetset; rm "$tmp/sd/REVIEWED_DIFF"; test "$(setgap)" -gt 0; }
check "a missing pin file fails the check" pin_missing
# shellcheck disable=SC2329 # called through `check`
identical_no_pin() { resetset; cp "$tmp/sd/pre-push" "$tmp/inst/pre-push"; cp "$tmp/sd/pre-commit" "$tmp/inst/pre-commit"; : >"$tmp/sd/REVIEWED_DIFF"; test "$(setgap)" -eq 0; }
check "byte-identical installed and staged files pass without any pin" identical_no_pin
# shellcheck disable=SC2329 # called through `check`
one_byte() { resetset; printf '#' >>"$tmp/sd/$1"; test "$(setgap)" -gt 0; }
check "a one-byte change to the staged pre-push fails the pin" one_byte pre-push
check "a one-byte change to the staged pre-commit fails the pin" one_byte pre-commit
# shellcheck disable=SC2329 # called through `check`
installed_byte() { resetset; printf '#' >>"$tmp/inst/$1"; test "$(setgap)" -gt 0; }
check "a one-byte change to the installed pre-commit fails the pin" installed_byte pre-commit
check "a one-byte change to the installed pre-push fails the pin" installed_byte pre-push
# The staged pre-commit: the case that the old "only adds lines" heuristic passed (#268).
# shellcheck disable=SC2329 # called through `check`
pc_exit0() { resetset; { head -n1 "$tmp/bsd/pre-commit"; echo 'exit 0'; tail -n +2 "$tmp/bsd/pre-commit"; } >"$tmp/sd/pre-commit"; test "$(setgap)" -gt 0; }
check "an inserted exit 0 in the staged pre-commit fails" pc_exit0
# shellcheck disable=SC2329 # called through `check`
pc_moved() { resetset; awk '/^vault_db=/ { held=$0; next } { print } /^vault_bin=/ { print held }' "$tmp/bsd/pre-commit" >"$tmp/sd/pre-commit"; ! cmp -s "$tmp/sd/pre-commit" "$tmp/bsd/pre-commit" && test "$(sort "$tmp/sd/pre-commit" | md5sum)" = "$(sort "$tmp/bsd/pre-commit" | md5sum)" && test "$(setgap)" -gt 0; }
check "a moved block in the staged pre-commit (same lines, other order) fails" pc_moved
# shellcheck disable=SC2329 # called through `check`
pc_trunc() { resetset; head -n -1 "$tmp/bsd/pre-commit" >"$tmp/sd/pre-commit"; test "$(setgap)" -gt 0; }
check "a truncated staged pre-commit fails" pc_trunc
# shellcheck disable=SC2329 # called through `check`
pc_trunc_byte() { resetset; head -c -1 "$tmp/bsd/pre-commit" >"$tmp/sd/pre-commit"; test "$(setgap)" -gt 0; }
check "a staged pre-commit truncated by one byte fails" pc_trunc_byte
# shellcheck disable=SC2329 # called through `check`
pc_only_adds() { resetset; sed 's/^set -euo pipefail$/set -euo pipefail\n: added/' "$tmp/bsd/pre-commit" >"$tmp/sd/pre-commit"; test "$(diff -u "$tmp/inst/pre-commit" "$tmp/sd/pre-commit" | grep '^-' | grep -vc '^---' || true)" -eq 0 && test "$(setgap)" -gt 0; }
check "a staged pre-commit that only adds lines to the installed one still fails when unpinned" pc_only_adds
# shellcheck disable=SC2329 # called through `check`
pc_trunc_added() { resetset; grep -v 'vault scan found a vault value' "$tmp/bsd/pre-commit" >"$tmp/sd/pre-commit"; ! cmp -s "$tmp/sd/pre-commit" "$tmp/bsd/pre-commit" && test "$(setgap)" -gt 0; }
check "a staged pre-commit truncated inside the added block (the scan failure no longer refuses) fails" pc_trunc_added
# shellcheck disable=SC2329 # called through `check`
pc_flip_added() { resetset; sed 's/vault scan found a vault value, or could not run (see above)" >&2; exit 1;/vault scan found a vault value, or could not run (see above)" >\&2; exit 0;/' "$tmp/bsd/pre-commit" >"$tmp/sd/pre-commit"; ! cmp -s "$tmp/sd/pre-commit" "$tmp/bsd/pre-commit" && test "$(setgap)" -gt 0; }
check "a one-byte flip inside the added block (the scan failure exits 0) fails" pc_flip_added
# Install compatibility (#268 round 2): after the owner installs the staged hooks, nothing may break.
# shellcheck disable=SC2329 # called through `check`
installed_all() { resetset; cp "$tmp/sd/pre-push" "$tmp/inst/pre-push"; cp "$tmp/sd/pre-commit" "$tmp/inst/pre-commit"; }
# shellcheck disable=SC2329 # called through `check`
after_install_stale() { installed_all; test "$(setgap 2>/dev/null)" -eq 0; }
check "after install the pins are stale: the check still passes" after_install_stale
# shellcheck disable=SC2329 # called through `check`
after_install_noted() { local o; installed_all; o=$(setgap 2>&1 >/dev/null); grep -q 'stale pin for pre-commit' <<<"$o"; }
check "a stale pin is noted on stderr" after_install_noted
# shellcheck disable=SC2329 # called through `check`
staged_dir_deleted() { resetset; rm -rf "$tmp/sd"; test "$(setgap)" -eq 0; }
check "a deleted staged dir passes" staged_dir_deleted
# shellcheck disable=SC2329 # called through `check`
staged_dir_empty_set() { resetset; rm "$tmp/sd/pre-commit" "$tmp/sd/pre-push"; : >"$tmp/sd/REVIEWED_DIFF"; test "$(setgap)" -eq 0; }
check "a staged dir with only the excluded files passes" staged_dir_empty_set
# shellcheck disable=SC2329 # called through `check`
staged_symlink() { resetset; rm "$tmp/sd/pre-commit"; ln -s "$tmp/inst/pre-commit" "$tmp/sd/pre-commit"; test "$(setgap)" -gt 0; }
check "a staged symlink, even to the installed hook, fails" staged_symlink
# shellcheck disable=SC2329 # called through `check`
newline_name() { resetset; printf 'x\n' >"$tmp/sd/"$'pre-commit\npre-push'; test "$(setgap)" -gt 0; }
check "a staged file whose name holds a newline fails" newline_name
# shellcheck disable=SC2329 # called through `check`
excluded_not_file() { resetset; rm "$tmp/sd/README.md"; mkdir "$tmp/sd/README.md"; test "$(setgap)" -gt 0; }
check "README.md that is not a regular file fails" excluded_not_file
# shellcheck disable=SC2329 # called through `check`
malformed_all_identical() { installed_all; printf 'EXEMPT=x\n' >"$tmp/sd/REVIEWED_DIFF"; test "$(setgap 2>/dev/null)" -gt 0; }
check "a malformed pin file fails even when every file is identical" malformed_all_identical
# shellcheck disable=SC2329 # called through `check`
unreadable_dir() { resetset; chmod 000 "$tmp/sd"; local g; g=$(setgap); chmod 755 "$tmp/sd"; test "$g" -gt 0; }
# shellcheck disable=SC2329 # called through `check`
exec_only_dir() { resetset; rm "$tmp/sd/pre-commit" "$tmp/sd/pre-push"; : >"$tmp/sd/REVIEWED_DIFF"; chmod 100 "$tmp/sd"; local g; g=$(setgap); chmod 755 "$tmp/sd"; test "$g" -gt 0; }
if [[ "$EUID" -eq 0 ]]; then
  ok "an unreadable staged dir fails (skipped: running as root, permissions do not bind)"
  ok "an execute-only staged dir with an empty pin file fails (skipped: running as root)"
else
  check "an unreadable staged dir fails" unreadable_dir
  check "an execute-only (--x) staged dir with an empty pin file fails" exec_only_dir
fi
# shellcheck disable=SC2329 # called through `check`
dangling_dir() { resetset; rm -rf "$tmp/sd"; ln -s "$tmp/nonexistent-target" "$tmp/sd"; test "$(setgap)" -gt 0; }
check "a dangling symlink at the staged dir path fails" dangling_dir
# The set itself.
# shellcheck disable=SC2329 # called through `check`
identical_new() { resetset; printf '#!/bin/sh\nexit 0\n' >"$tmp/sd/post-commit"; cp "$tmp/sd/post-commit" "$tmp/inst/post-commit"; test "$(setgap)" -eq 0; }
check "a new staged file byte-identical to its installed one passes without a pin" identical_new
# shellcheck disable=SC2329 # called through `check`
new_unpinned_differs() { resetset; printf '#!/bin/sh\nexit 0\n' >"$tmp/sd/post-commit"; printf '#!/bin/sh\nexit 1\n' >"$tmp/inst/post-commit"; test "$(setgap)" -gt 0; }
check "a new staged file that differs from its installed one and has no pin fails" new_unpinned_differs
# shellcheck disable=SC2329 # called through `check`
no_counterpart() { resetset; printf '#!/bin/sh\nexit 0\n' >"$tmp/sd/post-commit"; test "$(setgap)" -gt 0; }
check "a staged file with no installed counterpart fails" no_counterpart
# shellcheck disable=SC2329 # called through `check`
no_counterpart_pinned() {
  resetset; printf '#!/bin/sh\nexit 0\n' >"$tmp/sd/post-commit"
  printf 'post-commit INSTALLED_SHA256=%s STAGED_SHA256=%s\n' "$(sha256sum <"$tmp/sd/post-commit" | cut -d' ' -f1)" "$(sha256sum <"$tmp/sd/post-commit" | cut -d' ' -f1)" >>"$tmp/sd/REVIEWED_DIFF"
  test "$(setgap)" -gt 0
}
check "a pinned staged file with no installed counterpart still fails" no_counterpart_pinned
# shellcheck disable=SC2329 # called through `check`
dotfile() { resetset; printf 'x\n' >"$tmp/sd/.hidden"; test "$(setgap)" -gt 0; }
check "a hidden file in the staged dir is part of the set and fails" dotfile
# shellcheck disable=SC2329 # called through `check`
subdir() { resetset; mkdir "$tmp/sd/sub"; test "$(setgap)" -gt 0; }
check "a subdirectory in the staged dir fails" subdir
# shellcheck disable=SC2329 # called through `check`
pin_edit() { resetset; "$@" "$tmp/sd/REVIEWED_DIFF"; test "$(setgap)" -gt 0; }
pcs=$(sha256sum <"$tmp/bsd/pre-commit" | cut -d' ' -f1); pci=$(sha256sum <"$tmp/binst/pre-commit" | cut -d' ' -f1)
# shellcheck disable=SC2329 # called through `check`
add_line() { printf '%s\n' "$1" >>"$2"; }
check "a duplicate pin line fails" pin_edit add_line "pre-commit INSTALLED_SHA256=$pci STAGED_SHA256=$pcs"
check "an unknown key in a pin line fails" pin_edit add_line "pre-push INSTALLED_SHA256=$pci STAGED_SHA256=$pcs OTHER=1"
check "an unknown line in the pin file fails" pin_edit add_line "EXEMPT=pre-commit"
check "a malformed (short) hex value fails" pin_edit add_line "x INSTALLED_SHA256=${pci:0:63} STAGED_SHA256=$pcs"
check "a malformed (upper-case) hex value fails" pin_edit add_line "x INSTALLED_SHA256=${pci^^} STAGED_SHA256=$pcs"
check "a pin line with a path in its name fails" pin_edit add_line "../x INSTALLED_SHA256=$pci STAGED_SHA256=$pcs"
check "a pin for a file that is not in the staged dir fails" pin_edit add_line "post-commit INSTALLED_SHA256=$pci STAGED_SHA256=$pcs"
check "a pin line with trailing space fails" pin_edit add_line "pre-commit INSTALLED_SHA256=$pci STAGED_SHA256=$pcs "
# shellcheck disable=SC2329 # called through `check`
pin_swapped() { resetset; printf 'pre-commit INSTALLED_SHA256=%s STAGED_SHA256=%s\n' "$pcs" "$pci" >"$tmp/sd/REVIEWED_DIFF"; grep '^pre-push ' "$tmp/bsd/REVIEWED_DIFF" >>"$tmp/sd/REVIEWED_DIFF"; test "$(setgap)" -gt 0; }
check "swapped INSTALLED and STAGED values fail" pin_swapped
# shellcheck disable=SC2329 # called through `check`
pin_for_other_file() { resetset; { grep '^pre-push ' "$tmp/bsd/REVIEWED_DIFF"; printf 'pre-commit INSTALLED_SHA256=%s STAGED_SHA256=%s\n' "$(sha256sum <"$tmp/bsd/pre-push" | cut -d' ' -f1)" "$pcs"; } >"$tmp/sd/REVIEWED_DIFF"; test "$(setgap)" -gt 0; }
check "a pin whose installed value is another file's hash fails" pin_for_other_file
# shellcheck disable=SC2329 # called through `check`
pin_file_cannot_exclude() { resetset; printf 'x\n' >"$tmp/sd/REVIEWED_DIFF.bak"; test "$(setgap)" -gt 0; }
check "a file named like the pin file plus a suffix is in the set and fails" pin_file_cannot_exclude
# shellcheck disable=SC2329 # called through `check`
pin_comment_ok() { resetset; { echo '# a comment'; echo; cat "$tmp/bsd/REVIEWED_DIFF"; } >"$tmp/sd/REVIEWED_DIFF"; test "$(setgap)" -eq 0; }
check "comments and blank lines in the pin file are fine" pin_comment_ok
# Self-test: every mutant of a security-relevant line is rejected by the same check (mutants live in $tmp only).
# shellcheck disable=SC2329 # called through `check`
mut() { resetset; sed -E "$1" "$tmp/bsd/pre-push" >"$tmp/sd/pre-push"; ! cmp -s "$tmp/sd/pre-push" "$tmp/bsd/pre-push" || return 1; test "$(setgap)" -gt 0; }
# shellcheck disable=SC2016 # the sed expressions are literal shell text
{
check "the staged-set check rejects a disabled main condition" mut 's/refs\/heads\/main\|refs\/heads\/master\) refuse/refs\/heads\/main) refuse/'
check "the staged-set check rejects a disabled tag condition" mut 's/then refuse "existing tags/then true "existing tags/'
check "the staged-set check rejects true || refuse" mut 's/git cat-file -e "\$rsha\^\{commit\}" 2>\/dev\/null \|\| refuse/true || refuse/'
check "the staged-set check rejects a workflow-inspection failure that no longer refuses" mut 's/2>\/dev\/null\) \|\| refuse "cannot inspect/2>\/dev\/null) || true refuse "cannot inspect/'
check "the staged-set check rejects a dropped refusal" mut 's/^( +)refuse "non-fast-forward \/ force push" "ref:\$idx"/\1true "non-fast-forward \/ force push"/'
check "the staged-set check rejects a refusal moved into a dead function" mut 's/^( +)(git cat-file -e .*)$/\1_dead() { \2; }/'
check "the staged-set check rejects code after the detail: & #" mut 's/(refuse "unknown remote state; fetch first" "ref:\$idx at \$rsha")$/\1 \& #"/'
check "the staged-set check rejects code after the detail: a piped refusal (main)" mut 's/(refuse "never push to main; open a PR" "ref:\$idx") ;;/\1 | true "" ;;/'
check "the staged-set check rejects code after the detail: a piped refusal (unknown remote)" mut 's/(refuse "unknown remote state; fetch first" "ref:\$idx at \$rsha")$/\1 | true ""/'
check "the staged-set check rejects code after the detail: a piped refusal (workflow inspection)" mut 's/(refuse "cannot inspect the pushed commits for workflow changes" "ref:\$idx")$/\1 | true ""/'
check "the staged-set check rejects code after the detail: exit 0" mut 's/(refuse "unknown remote state; fetch first" "ref:\$idx at \$rsha")$/\1; exit 0; : ""/'
check "the staged-set check rejects a redefinition of refuse" mut 's/(refuse "unknown remote state; fetch first" "ref:\$idx at \$rsha")$/\1; refuse() { :; }; : ""/'
check "the staged-set check rejects a detail that prints the update line" mut 's/(refuse "existing tags are immutable[^"]*") "ref:\$idx"/\1 "$line"/'
check "the staged-set check rejects a detail that prints the local ref" mut 's/(refuse "deleting remote branches requires the user") "ref:\$idx"/\1 "${line%% *}"/'
check "the staged-set check rejects a detail that prints the remote ref" mut 's/(refuse "non-fast-forward \/ force push") "ref:\$idx"/\1 "${rref}"/'
}
check "no WARDENLENS_BIN override in either hook" bash -c "! grep -q 'WARDENLENS_BIN' '$hs/pre-push' '$hs/pre-commit' || ! grep -v '^#' '$hs/pre-push' '$hs/pre-commit' | grep -q 'WARDENLENS_BIN'"
check "the hooks never consult GITHUB_ACTIONS" bash -c "! grep -v '^#' '$hs/pre-push' '$hs/pre-commit' | grep -q GITHUB_ACTIONS"
check "the scanner is the fixed installed path" bash -c "grep -q 'vault_bin=\$HOME/.cargo/bin/wardenlens' '$hs/pre-push' && grep -q 'vault_bin=\$HOME/.cargo/bin/wardenlens' '$hs/pre-commit'"

# 3: a fake scanner. It records its arguments and the vault variables it can see, prints a hit line, and exits $STUB_EXIT.
fake() {
  cat >"$HOME/.cargo/bin/wardenlens" <<STUB
#!/usr/bin/env bash
{ printf 'ARGS %s\n' "\$*"; printf 'ENV vault=%s keyfile=%s xdg=%s\n' "\${WARDENLENS_VAULT-unset}" "\${WARDENLENS_VAULT_KEY_FILE-unset}" "\${XDG_DATA_HOME-unset}"; } >>"$tmp/calls"
echo "e:x secret somewhere"
exit $1
STUB
  chmod +x "$HOME/.cargo/bin/wardenlens"
}
: >"$tmp/calls"
db=$HOME/.local/share/wardenlens/dev-vault.db

# A bare remote, a clone with the staged hooks, one pushed branch and one local commit on top.
mkdir -p "$tmp/hooks"; ln -s "$tmp/bsd/pre-push" "$tmp/hooks/pre-push"; ln -s "$tmp/bsd/pre-commit" "$tmp/hooks/pre-commit"
git init -q --bare -b main "$tmp/remote.git"
git clone -q "$tmp/remote.git" "$tmp/w" 2>/dev/null
w=$tmp/w
git -C "$w" config user.email t@example.com; git -C "$w" config user.name t
echo 1 >"$w/f"; git -C "$w" add f; git -C "$w" commit -q -m base
git -C "$w" push -q origin HEAD:refs/heads/main
git -C "$w" checkout -q -b feat/x; echo x >"$w/x"; git -C "$w" add x; git -C "$w" commit -q -m x
git -C "$w" push -q origin feat/x
git -C "$w" config core.hooksPath "$tmp/hooks"
mkdir -p "$tmp/fakebin"; printf '#!/bin/sh\nexit 0\n' >"$tmp/fakebin/cargo"; chmod +x "$tmp/fakebin/cargo"
export PATH="$tmp/fakebin:$PATH"
n=0
# A commit made only to have something to push: plumbing, so the hooks under test do not run for it.
more() {
  local tree c
  n=$((n + 1)); echo "more $n" >>"$w/x"; git -C "$w" add x
  tree=$(git -C "$w" write-tree); c=$(git -C "$w" commit-tree "$tree" -p HEAD -m "more $n")
  git -C "$w" update-ref HEAD "$c"
}
# shellcheck disable=SC2329 # called through `check`
push() { git -C "$w" push -q origin "$@" 2>"$tmp/push.err"; }

# no vault: skipped (printed once per push), pushes and commits go through.
more
check "pre-push, no vault: allowed" push feat/x
check "pre-push, no vault: says SKIPPED once" test "$(grep -c SKIPPED "$tmp/push.err")" -eq 1
check "pre-push, no vault: no scanner call" test ! -s "$tmp/calls"
echo y >"$w/y"; git -C "$w" add y
check "pre-commit, no vault: allowed and says SKIPPED" bash -c "git -C '$w' commit -m y 2>&1 | grep -q SKIPPED"
export WARDENLENS_REQUIRE_VAULT=1
more
checkf "pre-push, no vault + WARDENLENS_REQUIRE_VAULT=1: refused" push feat/x
echo z >"$w/z"; git -C "$w" add z
checkf "pre-commit, no vault + WARDENLENS_REQUIRE_VAULT=1: refused" git -C "$w" commit -m z
git -C "$w" reset -q --hard HEAD
unset WARDENLENS_REQUIRE_VAULT

# a vault but no installed scanner: refused (fails closed), with the install command.
: >"$db"
checkf "pre-push, vault but no scanner: refused" push feat/x
check "the refusal names the install command" grep -q 'cargo install --locked --path crates/wardenlens-cli' "$tmp/push.err"
echo z >"$w/z"; git -C "$w" add z
checkf "pre-commit, vault but no scanner: refused" git -C "$w" commit -m z

# a vault and a scanner.
fake 0
: >"$tmp/calls"
old=$(git -C "$w" rev-parse origin/feat/x); new=$(git -C "$w" rev-parse HEAD)
check "pre-push, scan clean: allowed" push feat/x
check "pre-push scans <remote sha>..<local sha> with the fixed options" grep -qx "ARGS vault scan --default-paths --range=$old..$new --remote=origin --ref=refs/heads/feat/x --ref=refs/heads/feat/x" "$tmp/calls"
check "pre-commit, scan clean: allowed" git -C "$w" commit -q -m z
check "pre-commit scans the staged blobs with the fixed options" grep -qx "ARGS vault scan --default-paths --staged" "$tmp/calls"
# a new branch: the all-zero remote sha.
git -C "$w" checkout -q -b feat/new
more
: >"$tmp/calls"
check "pre-push, new branch: allowed" push feat/new
check "a new branch is scanned from the all-zero sha" grep -qE "^ARGS vault scan --default-paths --range=0{40}\.\.[0-9a-f]{40} --remote=origin --ref=refs/heads/feat/new --ref=refs/heads/feat/new$" "$tmp/calls"
# the variables are ignored: the scanner never sees them.
: >"$tmp/calls"; more
check "pre-push with WARDENLENS_VAULT* and XDG_DATA_HOME set: allowed" env WARDENLENS_VAULT=/nonexistent WARDENLENS_VAULT_KEY_FILE=/nonexistent XDG_DATA_HOME=/nonexistent git -C "$w" push -q origin feat/new
check "the scanner does not see WARDENLENS_VAULT*, XDG_DATA_HOME" grep -q "^ENV vault=unset keyfile=unset xdg=unset$" "$tmp/calls"
# WARDENLENS_BIN is no override: a different scanner there never runs.
printf '#!/bin/sh\necho OTHER >>"%s/other"\nexit 0\n' "$tmp" >"$tmp/other-bin"; chmod +x "$tmp/other-bin"
more
check "WARDENLENS_BIN is ignored" env WARDENLENS_BIN="$tmp/other-bin" git -C "$w" push -q origin feat/new
check "the other binary never ran" test ! -e "$tmp/other"
# GITHUB_ACTIONS does not skip a scan when a vault exists.
: >"$tmp/calls"; more
check "pre-push with GITHUB_ACTIONS=true still scans" env GITHUB_ACTIONS=true git -C "$w" push -q origin feat/new
check "the scanner ran under GITHUB_ACTIONS" test -s "$tmp/calls"
# hits (exit 1) and a scan that could not run (exit 2) refuse; nothing is pushed.
for code in 1 2; do
  fake "$code"; more
  before=$(git -C "$tmp/remote.git" rev-parse refs/heads/feat/new)
  checkf "pre-push, scanner exit $code: refused" push feat/new
  check "pre-push, scanner exit $code: the remote is unchanged" test "$(git -C "$tmp/remote.git" rev-parse refs/heads/feat/new)" = "$before"
  check "pre-push, scanner exit $code: the hit line is shown" grep -q 'e:x secret somewhere' "$tmp/push.err"
  echo "z$code" >"$w/z$code"; git -C "$w" add "z$code"
  checkf "pre-commit, scanner exit $code: refused" git -C "$w" commit -q -m "z$code"
  git -C "$w" reset -q --hard
done
# a remote given as a URL is not a name: nothing is excluded, the scan still runs.
fake 0; : >"$tmp/calls"; more
check "pre-push to a URL: allowed" git -C "$w" push -q "$tmp/remote.git" feat/new
check "pre-push to a URL: no --remote option" bash -c "grep -q '^ARGS' '$tmp/calls' && ! grep -q -- '--remote=' '$tmp/calls'"
# an annotated tag: its object is scanned.
git -C "$w" tag -a -m v1 v1
: >"$tmp/calls"
check "pushing a new tag: allowed" git -C "$w" push -q origin v1
check "the tag object is the end of the range" grep -qE "^ARGS vault scan --default-paths --range=0{40}\.\.$(git -C "$w" rev-parse v1) .* --ref=refs/tags/v1 --ref=refs/tags/v1$" "$tmp/calls"

# a push of two refs: one scan per update, each given every remote ref name in input order, then the local names.
fake 0; git -C "$w" checkout -q feat/x; more
git -C "$w" branch -q -f feat/two HEAD; git -C "$w" update-ref refs/heads/feat/two "$(git -C "$w" rev-parse HEAD)"
: >"$tmp/calls"
oldx=$(git -C "$tmp/remote.git" rev-parse refs/heads/feat/x); newx=$(git -C "$w" rev-parse feat/x); newtwo=$(git -C "$w" rev-parse feat/two)
check "a two-ref push: allowed" git -C "$w" push -q origin feat/x feat/two
check "a two-ref push: one scan per update" test "$(grep -c '^ARGS' "$tmp/calls")" -eq 2
check "a two-ref push: every scan gets the remote refs in input order, then the local ones" test "$(grep -c -- ' --ref=refs/heads/feat/x --ref=refs/heads/feat/two --ref=refs/heads/feat/x --ref=refs/heads/feat/two$' "$tmp/calls")" -eq 2
ranges=$(grep '^ARGS' "$tmp/calls" | grep -o -- '--range=[^ ]*')
check "a two-ref push: the first scan is the first update's range" test "$(sed -n 1p <<<"$ranges")" = "--range=$oldx..$newx"
check "a two-ref push: the second scan is the second update's range" test "$(sed -n 2p <<<"$ranges")" = "--range=0000000000000000000000000000000000000000..$newtwo"
# the scan runs before a refusal can print a name: a hit refuses as ref:<index> with nothing else.
fake 1
checkf "a hit refuses a push to main before the policy message" git -C "$w" push -q origin feat/x:refs/heads/main
check "the refusal names the update by index, not by name" bash -c "git -C '$w' push -q origin feat/x:refs/heads/main 2>&1 | grep -q 'ref:0' && ! git -C '$w' push -q origin feat/x:refs/heads/main 2>&1 | grep -q 'never push to main'"

# a deletion is scanned over the empty range <rsha>..<rsha> (so the ref name is still checked), then refused by policy.
fake 0; : >"$tmp/calls"
rsha=$(git -C "$tmp/remote.git" rev-parse refs/heads/feat/two)
del=":refs/heads/feat/two"
checkf "a deletion with a clean scan: still refused by the policy" git -C "$w" push -q origin "$del"
check "a deletion is scanned over --range=<rsha>..<rsha>" grep -q -- "^ARGS vault scan --default-paths --range=$rsha\.\.$rsha " "$tmp/calls"

# every policy refusal names the update by index, never by ref name (#128), whatever the refusal is.
fake 0
name="zq-ref-name-mark"
git -C "$w" checkout -q -b "feat/$name"; more
git -C "$w" push -q origin "feat/$name" 2>/dev/null   # the remote now has the branch
git -C "$w" reset -q --hard HEAD~1; more   # the local branch no longer descends from the remote one
checkf "a force push is refused" git -C "$w" push -q --force origin "feat/$name"
check "a force push refusal says ref:0 and never the name" bash -c "! git -C '$w' push -q --force origin 'feat/$name' 2>&1 | grep -q '$name'"
check "a force push refusal names the update by index" bash -c "git -C '$w' push -q --force origin 'feat/$name' 2>&1 | grep -q 'ref:0'"
check "a push to main is refused by index, not by name of the local ref" bash -c "out=\$(git -C '$w' push -q origin 'feat/$name:refs/heads/main' 2>&1); grep -q 'ref:0' <<<\"\$out\" && ! grep -q '$name' <<<\"\$out\""
check "a deletion is refused by index, not by name" bash -c "out=\$(git -C '$w' push -q origin ':refs/heads/feat/$name' 2>&1); grep -q 'ref:0' <<<\"\$out\" && ! grep -q '$name' <<<\"\$out\""

# a workflow-change refusal on a value-like branch name names the update by index and never prints the name or the path.
fake 0
wfname="zq-wf-branch-mark"
git -C "$w" checkout -q -b "feat/$wfname"
mkdir -p "$w/.github/workflows"; echo "name: zq-wf-file-mark" >"$w/.github/workflows/zq-wf-file-mark.yml"
git -C "$w" add .github; tree=$(git -C "$w" write-tree); c=$(git -C "$w" commit-tree "$tree" -p HEAD -m wf); git -C "$w" update-ref HEAD "$c"
checkf "a workflow change is refused" git -C "$w" push -q origin "feat/$wfname"
check "the workflow refusal is the workflow one and says ref:0" bash -c "git -C '$w' push -q origin 'feat/$wfname' 2>&1 | grep -q 'workflows.*ref:0'"
check "the workflow refusal prints neither the branch name nor the file name" bash -c "! git -C '$w' push -q origin 'feat/$wfname' 2>&1 | grep -q 'zq-wf-'"

exit $fail
