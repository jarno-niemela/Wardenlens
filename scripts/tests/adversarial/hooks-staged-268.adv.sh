#!/usr/bin/env bash
# Adversarial tests (#268 round 1) of hook_staged_gap (scripts/tests/lib/hook-pairing.sh): every entry of
# scripts/hooks-staged/ except README.md and REVIEWED_DIFF must be byte-identical to its installed counterpart or pinned by
# raw sha256, whatever its name or type, and nothing else may change the verdict. Copies live in a temp dir only.
set -uo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
fail=0
ok()  { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }
unset HOOK_PIN_FILE
# shellcheck disable=SC1091 # sourced helper
source "$root/scripts/tests/lib/hook-pairing.sh"
# The fixture is NON-identical and pinned whatever the install state (hook_fixture_set): $tmp/bsd, $tmp/binst.
hook_fixture_set "$tmp/bsd" "$tmp/binst"
resetset() {
  rm -rf "$tmp/sd" "$tmp/inst"; mkdir -p "$tmp/sd" "$tmp/inst"
  cp -a "$tmp/bsd/." "$tmp/sd/"; cp -a "$tmp/binst/." "$tmp/inst/"
}
gap() { hook_staged_gap "$tmp/sd" "$tmp/inst" 2>/dev/null; }
want_fail() { if [[ "$(gap)" -gt 0 ]]; then ok "$1"; else bad "$1"; fi; }
want_pass() { if [[ "$(gap)" -eq 0 ]]; then ok "$1"; else bad "$1"; fi; }

resetset; want_pass "control: an unmodified copy of the staged set passes"

# Names with a newline: the listing is newline-separated, so one entry can read as zero, one or two known names.
evil=$'#!/usr/bin/env bash\nexit 0\n'
for name in $'\n' $'\n\n' $'\npre-push' $'pre-push\n' $'pre-commit\npre-push'; do
  resetset; printf '%s' "$evil" >"$tmp/sd/$name"
  want_fail "an unpinned staged file named $(printf '%q' "$name") fails"
done

# The exclusion list names two FILES; a directory (or other non-file) with an excluded name is not one of them.
resetset; rm "$tmp/sd/README.md"; mkdir "$tmp/sd/README.md"; printf '%s' "$evil" >"$tmp/sd/README.md/pre-commit"
want_fail "a directory named README.md holding a hook fails"

# Once every staged hook is installed and removed from the staged dir, nothing is left to check: that is a pass.
resetset; rm "$tmp/sd/pre-commit" "$tmp/sd/pre-push"; grep -E '^(#|$)' "$tmp/bsd/REVIEWED_DIFF" >"$tmp/sd/REVIEWED_DIFF"
want_pass "a staged dir with only README.md and an empty pin file passes"

# Attacks that must keep failing (coverage beyond hooks-staged.test.sh).
resetset; printf '%s' "$evil" >"$tmp/sd/pre-commit"
pin_evil() { printf 'pre-commit INSTALLED_SHA256=%s STAGED_SHA256=%s\n' "$(sha256sum <"$tmp/inst/pre-commit" | cut -d' ' -f1)" "$(sha256sum <"$tmp/sd/pre-commit" | cut -d' ' -f1)"; }
pin_evil >"$tmp/evil-pin"
if [[ "$(HOOK_PIN_FILE=$tmp/evil-pin gap)" -gt 0 ]]; then ok "HOOK_PIN_FILE does not redirect hook_staged_gap"; else bad "HOOK_PIN_FILE does not redirect hook_staged_gap"; fi
resetset; printf '%s' "$evil" >"$tmp/sd/pre-commit"; { pin_evil; pin_evil; } >"$tmp/sd/REVIEWED_DIFF.x"
want_fail "pins in a second file beside REVIEWED_DIFF are not read"
resetset; printf '%s' "$evil" >"$tmp/sd/pre-commit"; { grep '^pre-push ' "$tmp/bsd/REVIEWED_DIFF"; pin_evil | tr -d '\n'; printf '\r\n'; } >"$tmp/sd/REVIEWED_DIFF"
want_fail "a CRLF pin line for the mutant fails"
resetset; rm "$tmp/sd/pre-commit"; ln -s "$tmp/inst/pre-commit" "$tmp/sd/pre-commit"
want_fail "a staged symlink to the installed file fails (the staged set is regular files only; ruling of round 2)"
resetset; printf '%s' "$evil" >"$tmp/evilfile"; rm "$tmp/sd/pre-commit"; ln -s "$tmp/evilfile" "$tmp/sd/pre-commit"
want_fail "a staged symlink to an unpinned file fails"
resetset; rm "$tmp/inst/pre-commit"; ln -s "$tmp/sd/pre-commit" "$tmp/inst/pre-commit"
want_pass "control: an installed symlink to the staged file is the trusted side (identical)"
resetset; chmod 000 "$tmp/sd/pre-commit"; want_fail "an unreadable staged file fails"; chmod 644 "$tmp/sd/pre-commit"
resetset; rm "$tmp/sd/pre-commit"; mkdir "$tmp/sd/pre-commit"; want_fail "a directory named pre-commit fails"
resetset; rm "$tmp/inst/pre-commit"; mkdir "$tmp/inst/pre-commit"; want_fail "an installed counterpart that is a directory fails"
resetset; printf 'x\n' >"$tmp/sd/-n"; cp "$tmp/sd/-n" "$tmp/inst/-n"; printf 'y\n' >"$tmp/sd/-n"; want_fail "a dash-named file that differs fails"
resetset; printf 'x\n' >"$tmp/sd/*"; want_fail "a file named * fails"
resetset; printf '%s' "$evil" >"$tmp/sd/pre-commit"; ln -s /dev/null "$tmp/sd/REVIEWED_DIFF.lnk"; want_fail "an unpinned pre-commit fails with a symlink beside the pin file"
resetset; printf '%s' "$evil" >"$tmp/sd/pre-commit"; rm "$tmp/sd/REVIEWED_DIFF"; mkdir "$tmp/sd/REVIEWED_DIFF"; want_fail "a pin path that is a directory fails"
resetset; { cat "$tmp/bsd/REVIEWED_DIFF"; printf '.. INSTALLED_SHA256=%s STAGED_SHA256=%s\n' "$(printf 0%.0s {1..64})" "$(printf 0%.0s {1..64})"; } >"$tmp/sd/REVIEWED_DIFF"
want_fail "a pin named .. fails"
resetset; { cat "$tmp/bsd/REVIEWED_DIFF"; printf '. INSTALLED_SHA256=%s STAGED_SHA256=%s\n' "$(printf 0%.0s {1..64})" "$(printf 0%.0s {1..64})"; } >"$tmp/sd/REVIEWED_DIFF"
want_fail "a pin named . fails"
# The real set, through a relative CDPATH-sensitive cd: CDPATH must not make the check pass for another tree.
if [[ "$(cd "$root" && CDPATH=/nonexistent bash -c 'source scripts/tests/lib/hook-pairing.sh; hook_staged_gap' 2>/dev/null)" -eq 0 ]]; then
  ok "control: the real set passes when sourced by a relative path"
else
  bad "control: the real set passes when sourced by a relative path"
fi

# TEST-8: two guards of hook_staged_gap that no other test reaches (each was mutated to a pass and nothing failed).
resetset; cp "$tmp/sd/pre-commit" "$tmp/inst/pre-commit"; cp "$tmp/sd/pre-push" "$tmp/inst/pre-push"; printf 'EXEMPT=pre-commit\n' >"$tmp/sd/REVIEWED_DIFF"
want_fail "a malformed pin file fails even when every staged file is byte-identical"
if [[ "$EUID" -eq 0 ]]; then ok "an unreadable staged dir fails (skipped: running as root)"; else resetset; chmod 000 "$tmp/sd"; want_fail "an unreadable staged dir fails"; chmod 755 "$tmp/sd"; fi
if [[ "$EUID" -eq 0 ]]; then ok "an execute-only staged dir with an empty pin file fails (skipped: running as root)"; else resetset; rm "$tmp/sd/pre-commit" "$tmp/sd/pre-push"; : >"$tmp/sd/REVIEWED_DIFF"; chmod 100 "$tmp/sd"; want_fail "an execute-only (--x) staged dir with an empty pin file fails"; chmod 755 "$tmp/sd"; fi
resetset; rm -rf "$tmp/sd"; ln -s "$tmp/nonexistent-target" "$tmp/sd"; want_fail "a dangling symlink at the staged dir path fails"
resetset; rm -rf "$tmp/sd"; want_pass "a missing staged dir passes (the owner may delete the staged copies after installing; ruling of round 2)"
resetset; rm -rf "$tmp/sd"; printf x >"$tmp/sd"; want_fail "a staged path that is a file, not a directory, fails"

# The approved pre-commit: the scanner cannot be redirected by the variables the hook claims to ignore.
pc=$root/scripts/hooks-staged/pre-commit
[[ -f "$pc" ]] || pc=$root/.githooks/pre-commit   # the staged dir is gone after an install
for v in WARDENLENS_BIN WARDENLENS_VAULT WARDENLENS_VAULT_KEY WARDENLENS_VAULT_KEY_FILE XDG_DATA_HOME XDG_CONFIG_HOME GITHUB_ACTIONS; do
  # every mention outside comments must be an `env -u` of it
  if grep -v '^[[:space:]]*#' "$pc" | grep -F "$v" | grep -qvE -- "-u $v( |$)"; then bad "the staged pre-commit only unsets $v"; else ok "the staged pre-commit only unsets $v"; fi
done
exit "$fail"
