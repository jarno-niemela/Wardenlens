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
tmp=$(mktemp -d); trap 'chmod -R u+rwx "$tmp" 2>/dev/null; rm -rf "$tmp"' EXIT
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
# The provenance allow-list (#366, ADR 0014 9.3): installed as .claude/hooks/provenance/allowlist.json, which lives under the
# parent of the installed-hooks directory ($tmp/.claude/... for the fixture $tmp/inst). Pinned `INSTALLED_SHA256=ABSENT` while
# not installed. Every case below builds on the fixture plus the REAL staged file (a synthetic one when it is absent).
al=provenance-allowlist.json
al_src=$staged/$al; [[ -f "$al_src" && ! -L "$al_src" ]] || al_src=$tmp/al.fixture
[[ -f "$al_src" ]] || printf '{"version":1}\n' >"$al_src"
al_inst=$tmp/.claude/hooks/provenance/allowlist.json
al_sha() { sha256sum <"$1" | cut -d' ' -f1; }
# shellcheck disable=SC2329 # called through `check`
alset() { resetset; rm -rf "$tmp/.claude"; cp "$al_src" "$tmp/sd/$al"; printf '%s INSTALLED_SHA256=ABSENT STAGED_SHA256=%s\n' "$al" "$(al_sha "$tmp/sd/$al")" >>"$tmp/sd/REVIEWED_DIFF"; }
# shellcheck disable=SC2329 # called through `check`
alinstall() { mkdir -p "$(dirname "$al_inst")"; cp "$1" "$al_inst"; }
# shellcheck disable=SC2329 # called through `check`
al_absent_ok() { alset; test "$(setgap)" -eq 0; }
check "allow-list: pinned ABSENT while the installed file is missing: accepted" al_absent_ok
# shellcheck disable=SC2329 # called through `check`
al_other_bytes() { alset; echo '{"version":1,"x":1}' >"$tmp/other.json"; alinstall "$tmp/other.json"; test "$(setgap)" -gt 0; }
check "allow-list: the installed file appears with other bytes: refused" al_other_bytes
# shellcheck disable=SC2329 # called through `check`
al_identical() { alset; alinstall "$tmp/sd/$al"; test "$(setgap 2>/dev/null)" -eq 0; }
check "allow-list: installed byte-identical: accepted (the pin is moot)" al_identical
# shellcheck disable=SC2329 # called through `check`
al_identical_noted() { local o; alset; alinstall "$tmp/sd/$al"; o=$(setgap 2>&1 >/dev/null); grep -q "stale pin for $al" <<<"$o"; }
check "allow-list: the ABSENT pin is noted stale once installed byte-identical" al_identical_noted
# shellcheck disable=SC2329 # called through `check`
al_dangling() { alset; mkdir -p "$(dirname "$al_inst")"; ln -s /nonexistent "$al_inst"; test "$(setgap)" -gt 0; }
check "allow-list: a dangling symlink at the installed path is not ABSENT: refused" al_dangling
# shellcheck disable=SC2329 # called through `check`
al_dir() { alset; mkdir -p "$al_inst"; test "$(setgap)" -gt 0; }
check "allow-list: a directory at the installed path is refused" al_dir
# shellcheck disable=SC2329 # called through `check`
al_staged_byte() { alset; printf ' ' >>"$tmp/sd/$al"; test "$(setgap)" -gt 0; }
check "allow-list: a one-byte change to the staged file fails the ABSENT pin" al_staged_byte
# shellcheck disable=SC2329 # called through `check`
al_unpinned() { alset; grep -v "^$al " "$tmp/sd/REVIEWED_DIFF" >"$tmp/pin.new"; cp "$tmp/pin.new" "$tmp/sd/REVIEWED_DIFF"; test "$(setgap)" -gt 0; }
check "allow-list: an unpinned staged file fails" al_unpinned
# shellcheck disable=SC2329 # called through `check`
al_pin_no_file() { alset; rm "$tmp/sd/$al"; test "$(setgap)" -gt 0; }
check "allow-list: a pin whose staged file is missing fails" al_pin_no_file
# shellcheck disable=SC2329 # called through `check`
al_dup_pin() { local l; alset; l=$(grep "^$al " "$tmp/sd/REVIEWED_DIFF"); echo "$l" >>"$tmp/sd/REVIEWED_DIFF"; test "$(setgap)" -gt 0; }
check "allow-list: a duplicate pin line fails" al_dup_pin
# shellcheck disable=SC2329 # called through `check`
al_unknown_key() { alset; echo "$al INSTALLED_SHA256=ABSENT STAGED_SHA256=$(al_sha "$tmp/sd/$al") EXTRA=1" >"$tmp/pin.new"; grep -v "^$al " "$tmp/sd/REVIEWED_DIFF" >>"$tmp/pin.new"; cp "$tmp/pin.new" "$tmp/sd/REVIEWED_DIFF"; test "$(setgap)" -gt 0; }
check "allow-list: an unknown key on the pin line fails" al_unknown_key
# shellcheck disable=SC2329 # called through `check`
al_lower_absent() { alset; sed -i "s/INSTALLED_SHA256=ABSENT/INSTALLED_SHA256=absent/" "$tmp/sd/REVIEWED_DIFF"; test "$(setgap)" -gt 0; }
check "allow-list: a mis-spelt marker fails" al_lower_absent
# shellcheck disable=SC2329 # called through `check`
al_symlink() { alset; rm "$tmp/sd/$al"; ln -s "$al_src" "$tmp/sd/$al"; test "$(setgap)" -gt 0; }
check "allow-list: a staged symlink fails" al_symlink
# ABSENT is for the mapped name only: a hook pinned ABSENT with no installed file still fails.
# shellcheck disable=SC2329 # called through `check`
hook_absent() { resetset; rm "$tmp/inst/pre-push"; sed -i "s/^pre-push INSTALLED_SHA256=[0-9a-f]*/pre-push INSTALLED_SHA256=ABSENT/" "$tmp/sd/REVIEWED_DIFF"; test "$(setgap)" -gt 0; }
check "an ABSENT pin for a hook that has no installed file still fails" hook_absent
# shellcheck disable=SC2329 # called through `check`
hook_absent_present() { resetset; sed -i "s/^pre-push INSTALLED_SHA256=[0-9a-f]*/pre-push INSTALLED_SHA256=ABSENT/" "$tmp/sd/REVIEWED_DIFF"; test "$(setgap)" -gt 0; }
check "an ABSENT pin for an installed hook fails" hook_absent_present
# shellcheck disable=SC2329 # called through `check`
al_other_still_checked() { alset; printf '#' >>"$tmp/sd/pre-push"; test "$(setgap)" -gt 0; }
check "allow-list pinned: the other staged files are still checked" al_other_still_checked
# shellcheck disable=SC2329 # called through `check`
al_after_cleanup() { alset; rm -rf "$tmp/.claude"; }
al_after_cleanup
# ABSENT is accepted only when the lookup really gives ENOENT (hook_enoent): a parent that cannot be searched makes `-e` and `-L`
# false too, and that is not absence. chmod on a scratch tree only; the cleanup restores the modes.
# shellcheck disable=SC2329 # called through `check`
al_eacces_dir() { alset; alinstall "$tmp/sd/$al"; chmod 0644 "$tmp/.claude/hooks/provenance"; local g; g=$(setgap 2>/dev/null); chmod 0755 "$tmp/.claude/hooks/provenance"; test "$g" -gt 0; }
check "allow-list: an installed file in a non-searchable provenance directory (EACCES) is not ABSENT: refused" al_eacces_dir
# shellcheck disable=SC2329 # called through `check`
al_eacces_up() { alset; alinstall "$tmp/sd/$al"; chmod 0000 "$tmp/.claude/hooks"; local g; g=$(setgap 2>/dev/null); chmod 0755 "$tmp/.claude/hooks"; test "$g" -gt 0; }
check "allow-list: an installed file under a non-searchable .claude/hooks (EACCES) is not ABSENT: refused" al_eacces_up
# shellcheck disable=SC2329 # called through `check`
al_enotdir() { alset; mkdir -p "$tmp/.claude"; echo x >"$tmp/.claude/hooks"; test "$(setgap 2>/dev/null)" -gt 0; }
check "allow-list: a regular file where a parent directory should be (ENOTDIR) is not ABSENT: refused" al_enotdir
# shellcheck disable=SC2329 # called through `check`
al_enoent_deep() { alset; mkdir -p "$tmp/.claude/hooks"; test "$(setgap 2>/dev/null)" -eq 0; }
check "control: .claude/hooks present but searchable and provenance missing is ENOENT: ABSENT accepted" al_enoent_deep
# shellcheck disable=SC2329 # called through `check`
enoent_modes() { mkdir -p "$tmp/en/a/b"; chmod 0755 "$tmp/en/a"; hook_enoent "$tmp/en/a/b/c" && ! { chmod 0600 "$tmp/en/a/b"; hook_enoent "$tmp/en/a/b/c"; }; local r=$?; chmod 0755 "$tmp/en/a/b"; return "$r"; }
check "hook_enoent: ENOENT under a searchable directory only" enoent_modes
# the library functions that take a pair: the decision is made on the MAPPED installed path, not on the path given.
# shellcheck disable=SC2329 # called through `check`
al_pair_mapped() {
  alset; alinstall "$al_src"; echo '{"version":1,"x":2}' >"$al_inst"
  [[ "$(HOOK_PIN_FILE="$tmp/sd/REVIEWED_DIFF" hook_pairing_gap "$tmp/inst/$al" "$tmp/sd/$al" 2>/dev/null)" -gt 0 ]]
}
check "hook_pairing_gap: ABSENT is not accepted while the MAPPED installed file exists" al_pair_mapped
# shellcheck disable=SC2329 # called through `check`
al_pair_absent() { alset; [[ "$(HOOK_PIN_FILE="$tmp/sd/REVIEWED_DIFF" hook_pairing_gap "$tmp/inst/$al" "$tmp/sd/$al" 2>/dev/null)" -eq 0 ]]; }
check "control: hook_pairing_gap accepts ABSENT while nothing is installed at the mapped path" al_pair_absent
# shellcheck disable=SC2329 # called through `check`
al_match_in_mapped() { alset; alinstall "$al_src"; echo '{"version":1,"x":2}' >"$al_inst"; ! hook_pins_match_in "$tmp/sd/REVIEWED_DIFF" "$tmp/inst/$al" "$tmp/sd/$al"; }
check "hook_pins_match_in: ABSENT is not accepted while the MAPPED installed file exists (default installed directory)" al_match_in_mapped
# hook_pins_parse refuses ABSENT for a name that is not mapped (a hook included), whatever the files hold.
# shellcheck disable=SC2329 # called through `check`
parse_absent_hook() { printf 'pre-push INSTALLED_SHA256=ABSENT STAGED_SHA256=%s\n' "$(al_sha "$tmp/bsd/pre-commit")" >"$tmp/pins.absent"; ! hook_pins_parse "$tmp/pins.absent" >/dev/null; }
check "hook_pins_parse: ABSENT for a name that is not in hook_installed_map is refused" parse_absent_hook
# shellcheck disable=SC2329 # called through `check`
parse_absent_mapped() { printf '%s INSTALLED_SHA256=ABSENT STAGED_SHA256=%s\n' "$al" "$(al_sha "$tmp/bsd/pre-commit")" >"$tmp/pins.absent"; hook_pins_parse "$tmp/pins.absent" >/dev/null; }
check "control: hook_pins_parse accepts ABSENT for the mapped name" parse_absent_mapped
# --show and --sha on a copy of the helper (the helper locates the repository from its own path): a dangling symlink at the
# installed path is not "not installed yet", and an unreadable parent is not either.
# shellcheck disable=SC2329 # called through `check`
show_copy() {
  local c=$tmp/showrepo
  rm -rf "$c"; mkdir -p "$c/scripts/tests/lib" "$c/scripts/hooks-staged" "$c/.githooks"
  cp "$root/scripts/tests/lib/hook-pairing.sh" "$c/scripts/tests/lib/"
  cp -a "$tmp/bsd/." "$c/scripts/hooks-staged/"; cp -a "$tmp/binst/." "$c/.githooks/"
  cp "$al_src" "$c/scripts/hooks-staged/$al"
  printf '%s INSTALLED_SHA256=ABSENT STAGED_SHA256=%s\n' "$al" "$(al_sha "$al_src")" >>"$c/scripts/hooks-staged/REVIEWED_DIFF"
}
# shellcheck disable=SC2329 # called through `check`
show_absent() { show_copy; bash "$tmp/showrepo/scripts/tests/lib/hook-pairing.sh" --show "$al" 2>&1 | grep -q 'not installed yet'; }
check "--show: nothing at the installed path says 'not installed yet'" show_absent
# shellcheck disable=SC2329 # called through `check`
show_dangling() { show_copy; mkdir -p "$tmp/showrepo/.claude/hooks/provenance"; ln -s /nonexistent "$tmp/showrepo/.claude/hooks/provenance/allowlist.json"; local o; o=$(bash "$tmp/showrepo/scripts/tests/lib/hook-pairing.sh" --show "$al" 2>&1); ! grep -q 'not installed yet' <<<"$o" && grep -q 'missing or not a regular file' <<<"$o"; }
check "--show: a dangling symlink at the installed path is not 'not installed yet'" show_dangling
# shellcheck disable=SC2329 # called through `check`
show_eacces() { show_copy; mkdir -p "$tmp/showrepo/.claude/hooks/provenance"; cp "$al_src" "$tmp/showrepo/.claude/hooks/provenance/allowlist.json"; chmod 0644 "$tmp/showrepo/.claude/hooks/provenance"; local o; o=$(bash "$tmp/showrepo/scripts/tests/lib/hook-pairing.sh" --show "$al" 2>&1); chmod 0755 "$tmp/showrepo/.claude/hooks/provenance"; ! grep -q 'not installed yet' <<<"$o"; }
check "--show: an installed file behind a non-searchable directory is not 'not installed yet'" show_eacces
# shellcheck disable=SC2329 # called through `check`
show_hook_missing() { show_copy; rm "$tmp/showrepo/.githooks/pre-push"; local o; o=$(bash "$tmp/showrepo/scripts/tests/lib/hook-pairing.sh" --show pre-push 2>&1); ! grep -q 'not installed yet' <<<"$o" && grep -q 'missing or not a regular file' <<<"$o"; }
check "--show: a missing installed hook (not a mapped name) is not 'not installed yet'" show_hook_missing
# shellcheck disable=SC2329 # called through `check`
sha_eacces() { show_copy; mkdir -p "$tmp/showrepo/.claude/hooks/provenance"; cp "$al_src" "$tmp/showrepo/.claude/hooks/provenance/allowlist.json"; chmod 0644 "$tmp/showrepo/.claude/hooks/provenance"; local o; o=$(bash "$tmp/showrepo/scripts/tests/lib/hook-pairing.sh" --sha 2>/dev/null); chmod 0755 "$tmp/showrepo/.claude/hooks/provenance"; ! grep -q 'INSTALLED_SHA256=ABSENT' <<<"$o"; }
check "--sha: prints no ABSENT line when the installed path cannot be looked up (EACCES)" sha_eacces
# shellcheck disable=SC2329 # called through `check`
declared_global() { bash -c "f() { source '$root/scripts/tests/lib/hook-pairing.sh'; }; f; [[ -n \"\${hook_installed_map[provenance-allowlist.json]:-}\" ]]"; }
check "hook_installed_map is global even when the library is sourced from inside a function" declared_global
if [[ "$staged_present" -eq 1 && -f "$staged/$al" ]]; then
  # the real pin line of the real file is ABSENT or stale: the real set passes either way (checked above); here the line itself.
  check "the real staged allow-list has exactly one pin line" test "$(grep -c "^$al " "$staged/REVIEWED_DIFF")" -eq 1
  check "--sha prints the ABSENT line for the real allow-list while it is not installed" bash -c "test -e '$root/.claude/hooks/provenance/allowlist.json' || '$root/scripts/tests/lib/hook-pairing.sh' --sha 2>/dev/null | grep -q '^$al INSTALLED_SHA256=ABSENT STAGED_SHA256='"
fi

# The staged allow-list matches the exact ADR 0014 9.3 schema (jq), and the strictness has teeth: synthetic variants are refused.
# shellcheck disable=SC2016 # jq program
al_schema='
  def cs($re): type == "string" and test($re);
  def obj_keys($k): type == "object" and (keys | sort) == ($k | sort);
  ["adversary","controller","implementer","planner","reviewer","security-auditor"] as $roles
  | ["medium","large","huge"] as $tiers
  | def istier: type == "string" and IN($tiers[]);
  (.models | if type == "array" then [.[] | .id?] else [] end) as $ids
  | obj_keys(["version","role_min_tier","models","aliases","owner"])
  and .version == 1
  and (.role_min_tier | obj_keys($roles) and all(.[]; istier))
  and (.models | type == "array" and length >= 1 and all(.[]; obj_keys(["vendor","id","tier","roles"])
        and (.vendor | cs("^[a-z0-9-]{1,32}$")) and (.id | cs("^[A-Za-z0-9._:/-]{1,64}$")) and (.tier | istier)
        and (.roles | type == "array" and length >= 1 and length == (unique | length)
             and all(.[]; cs("^[a-z0-9-]{1,32}$") and IN($roles[])))))
  and ($ids | length) == ($ids | unique | length)
  and (.aliases | type == "object" and (to_entries | all(.key | cs("^[a-z0-9-]{1,32}$"))) and all(.[]; type == "string" and IN($ids[])))
  and (.owner | obj_keys(["github_login"]) and (.github_login | cs("^[A-Za-z0-9-]{1,39}$")))'
# A duplicate key inside one object is invisible to jq after parsing (it keeps the last value), so the schema check is preceded
# by a pre-pass over the token stream: every leaf path must occur once (a repeated key repeats its paths).
# shellcheck disable=SC2329 # called through schema_ok
no_dup_keys() {
  local d
  d=$(jq -c --stream 'select(length == 2) | .[0]' "$1" | LC_ALL=C sort | uniq -d) || return 1
  [[ -z "$d" ]]
}
# shellcheck disable=SC2329 # called through `check`
schema_ok() { no_dup_keys "$1" && jq -e "$al_schema" "$1" >/dev/null; }
# shellcheck disable=SC2329 # called through `check`
variant_refused() { jq "$1" "$al_src" >"$tmp/variant.json" && ! schema_ok "$tmp/variant.json"; }
# shellcheck disable=SC2329 # called through `check`
dup_refused() {
  sed 's/"tier": "medium",/"tier": "huge", "tier": "medium",/' "$al_src" >"$tmp/dup.json"
  ! cmp -s "$al_src" "$tmp/dup.json" && jq -e "$al_schema" "$tmp/dup.json" >/dev/null && ! schema_ok "$tmp/dup.json"
}
if [[ -f "$staged/$al" ]]; then
  check "the staged allow-list matches the 9.3 schema" schema_ok "$staged/$al"
  check "the staged allow-list has exactly the three ruled models (ADR 0014 9.3: vendor, id, tier, roles)" bash -c "test \"\$(jq -c '.models' '$staged/$al')\" = '[{\"vendor\":\"anthropic\",\"id\":\"claude-opus-5-5\",\"tier\":\"large\",\"roles\":[\"controller\",\"planner\",\"reviewer\",\"security-auditor\",\"adversary\"]},{\"vendor\":\"anthropic\",\"id\":\"claude-fable-5-2\",\"tier\":\"huge\",\"roles\":[\"controller\",\"planner\",\"reviewer\",\"security-auditor\",\"adversary\",\"implementer\"]},{\"vendor\":\"anthropic\",\"id\":\"claude-sonnet-5-5\",\"tier\":\"medium\",\"roles\":[\"implementer\"]}]'"
  check "the staged allow-list role minimums are the ruled ones" bash -c "test \"\$(jq -c '.role_min_tier' '$staged/$al')\" = '{\"adversary\":\"large\",\"controller\":\"large\",\"implementer\":\"medium\",\"planner\":\"large\",\"reviewer\":\"large\",\"security-auditor\":\"large\"}'"
  check "the staged allow-list has the two aliases and the owner login" bash -c "jq -e '.aliases == {\"opus\":\"claude-opus-5-5\",\"sonnet\":\"claude-sonnet-5-5\"} and .owner == {\"github_login\":\"jarno-niemela\"}' '$staged/$al'"
  check "the staged allow-list ends with exactly one newline and has no CR" bash -c "test \"\$(tail -c1 '$staged/$al' | xxd -p)\" = 0a && ! grep -q \$'\\r' '$staged/$al' && test \"\$(tail -c2 '$staged/$al' | xxd -p)\" != 0a0a"
  check "schema: an unknown top-level key is refused" variant_refused '. + {extra: 1}'
  check "schema: an unknown model key is refused" variant_refused '.models[0].extra = 1'
  check "schema: a duplicate model id is refused" variant_refused '.models += [.models[0]]'
  check "schema: an unknown role in role_min_tier is refused" variant_refused '.role_min_tier.janitor = "large"'
  check "schema: an unknown role in a model is refused" variant_refused '.models[0].roles += ["janitor"]'
  check "schema: an unknown tier is refused" variant_refused '.models[0].tier = "giant"'
  check "schema: a bad model id charset is refused" variant_refused '.models[0].id = "claude opus"'
  check "schema: a bad vendor charset is refused" variant_refused '.models[0].vendor = "Anthropic"'
  check "schema: an alias to an unlisted id is refused" variant_refused '.aliases.opus = "claude-opus-9"'
  check "schema: a wrong version is refused" variant_refused '.version = 2'
  check "schema: an owner with an extra key is refused" variant_refused '.owner.email = "x"'
  check "schema control: the unmodified file passes schema_ok" schema_ok "$al_src"
  check "schema: a model tier that is an array is refused" variant_refused '.models[0].tier = ["large"]'
  check "schema: a role minimum that is an array is refused" variant_refused '.role_min_tier.reviewer = ["medium","large"]'
  check "schema: a role minimum that is a number is refused" variant_refused '.role_min_tier.reviewer = 1'
  check "schema: an alias value that is an array is refused" variant_refused '.aliases.opus = ["claude-opus-5-5"]'
  check "schema: models as an object is refused" variant_refused '.models = {a: .models[0]}'
  check "schema: a model's roles as an object is refused" variant_refused '.models[0].roles = {a: "reviewer"}'
  check "schema: role_min_tier as an array is refused" variant_refused '.role_min_tier = []'
  check "schema: aliases as an array is refused" variant_refused '.aliases = []'
  check "schema: owner as an array is refused" variant_refused '.owner = []'
  check "schema: a duplicate role in one model is refused" variant_refused '.models[0].roles += ["reviewer"]'
  check "schema: a duplicate key inside a model is refused (jq alone accepts it; the token-stream pre-pass refuses it)" dup_refused
  check "schema control: a harmless variant (a second listed model) passes" bash -c "jq '.models += [{vendor:\"other\",id:\"other-model-1\",tier:\"large\",roles:[\"reviewer\"]}]' '$al_src' >'$tmp/variant.json'"
  check "schema control: that variant is accepted by the program" schema_ok "$tmp/variant.json"
fi

# No shellcheck glob in scripts/gate or .github/workflows/ci.yml can match the installed allow-list path (9.3): shellcheck would
# read JSON as shell. Every unquoted word of every shellcheck command line is expanded as a glob against a scratch tree that
# holds the file, plus every directory level above it.
# Globbing is OFF while the lines are split into words (`set -f`): with it on, a glob that matches a real file of the current
# directory (the repository root, where the gate runs) would be replaced by that file name and never tried. Backslash-continued
# lines are joined first: scripts/gate's command spans four lines and the hooks globs are on the last one.
# shellcheck disable=SC2329 # called through `check`
no_glob_matches() {
  local - f=$1 tree=$tmp/globtree w rel hit=0 line cmds
  set -f
  rm -rf "$tree"; mkdir -p "$tree/.claude/hooks/provenance" "$tree/.githooks"
  : >"$tree/.claude/hooks/provenance/allowlist.json"; : >"$tree/.claude/hooks/guard-bash.sh"
  cmds=$(sed -e ':a' -e '/\\$/{N;s/\\\n[[:space:]]*/ /;ba' -e '}' "$f" | grep 'shellcheck' | grep -v '^[[:space:]]*#' | sed 's/^[[:space:]]*-[[:space:]]*run:[[:space:]]*//')
  while IFS= read -r line; do
    for w in $line; do
      case "$w" in *'*'*|*'?'*|*'['*) ;; *) continue ;; esac
      for rel in $(cd "$tree" && compgen -G "$w" || true); do
        if [[ "$rel" == .claude/hooks/provenance/* || "$rel" == .claude/hooks/provenance || "$rel" == *allowlist.json ]]; then hit=1; fi
      done
    done
  done <<<"$cmds"
  # a recursive or directory-wide glob over .claude/hooks is itself a refusal, whatever it matches today
  if grep -qE '\.claude/(\*\*|hooks/(\*\*|\*(/|[[:space:]]|$)|provenance))' <<<"$cmds"; then hit=1; fi
  test "$hit" -eq 0
}
check "scripts/gate: no shellcheck glob matches .claude/hooks/provenance/allowlist.json" no_glob_matches "$root/scripts/gate"
if [[ -f "$root/.github/workflows/ci.yml" ]]; then
  check ".github/workflows/ci.yml: no shellcheck glob matches .claude/hooks/provenance/allowlist.json" no_glob_matches "$root/.github/workflows/ci.yml"
else skip "ci.yml has no shellcheck glob over the allow-list"; fi
# the check has teeth: a widened glob is caught.
# shellcheck disable=SC2329 # called through `check`
widened() { printf 'shellcheck -x .claude/hooks/**/*\n' >"$tmp/gate.widened"; no_glob_matches "$tmp/gate.widened"; }
checkf "a widened glob (.claude/hooks/**) is caught" widened
# shellcheck disable=SC2329 # called through `check`
widened2() { printf 'shellcheck .claude/hooks/*/*\n' >"$tmp/gate.widened"; no_glob_matches "$tmp/gate.widened"; }
checkf "a one-level-deeper glob (.claude/hooks/*/*) is caught" widened2
# shellcheck disable=SC2329 # called through `check`
widened3() { printf 'shellcheck .claude/hooks/provenance/*\n' >"$tmp/gate.widened"; no_glob_matches "$tmp/gate.widened"; }
checkf "a glob over the provenance directory is caught" widened3
# shellcheck disable=SC2329 # called through `check`
widened_cwd() {
  # from a directory in which the glob matches a real file: with globbing on, the shell would replace it by that file name
  mkdir -p "$tmp/cwd/.claude/x/y"; : >"$tmp/cwd/.claude/x/y/z.json"
  printf 'shellcheck .claude/*/*/*.json\n' >"$tmp/gate.widened"
  (cd "$tmp/cwd" && no_glob_matches "$tmp/gate.widened")
}
checkf "a widened glob (.claude/*/*/*.json) is caught from a directory where it matches a real file" widened_cwd
# shellcheck disable=SC2329 # called through `check`
gate_widened() {
  # the REAL scripts/gate, its shellcheck command continued over several lines, with the hooks glob on the last one widened
  sed "s#\.claude/hooks/\*\.sh#$1#" "$root/scripts/gate" >"$tmp/gate.copy"
  ! cmp -s "$root/scripts/gate" "$tmp/gate.copy" && no_glob_matches "$tmp/gate.copy"
}
checkf "the real scripts/gate with a recursive glob on its continued line is caught" gate_widened '.claude/hooks/**/*'
checkf "the real scripts/gate with a one-level-deeper glob on its continued line is caught" gate_widened '.claude/hooks/*/*'
# shellcheck disable=SC2329 # called through `check`
gate_copy_ok() { cp "$root/scripts/gate" "$tmp/gate.copy"; no_glob_matches "$tmp/gate.copy"; }
check "control: an unmodified copy of scripts/gate is not caught" gate_copy_ok
# shellcheck disable=SC2329 # called through `check`
narrow_ok() { printf 'shellcheck .claude/hooks/*.sh .githooks/*\n' >"$tmp/gate.narrow"; no_glob_matches "$tmp/gate.narrow"; }
check "control: the current globs (.claude/hooks/*.sh, .githooks/*) are not caught" narrow_ok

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
