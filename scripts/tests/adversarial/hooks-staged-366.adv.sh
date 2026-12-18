#!/usr/bin/env bash
# Adversarial tests (#366 round 1) of the provenance allow-list pin (scripts/tests/lib/hook-pairing.sh: hook_installed_map
# and the INSTALLED_SHA256=ABSENT marker), the staged allow-list's 9.3 schema test and the shellcheck-glob test in
# scripts/tests/hooks-staged.test.sh. Copies live in a temp dir only; nothing under .claude/hooks or .githooks is written.
set -uo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
tmp=$(mktemp -d); trap 'chmod -R u+rwx "$tmp" 2>/dev/null; rm -rf "$tmp"' EXIT
fail=0
ok()  { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }
unset HOOK_PIN_FILE
# shellcheck disable=SC1091 # sourced helper
source "$root/scripts/tests/lib/hook-pairing.sh"
hook_fixture_set "$tmp/bsd" "$tmp/binst"
al=provenance-allowlist.json
al_inst=$tmp/.claude/hooks/provenance/allowlist.json
printf '{"version":1}\n' >"$tmp/al.fixture"
sha() { sha256sum <"$1" | cut -d' ' -f1; }
resetset() {
  chmod -R u+rwx "$tmp/.claude" 2>/dev/null; rm -rf "$tmp/sd" "$tmp/inst" "$tmp/.claude"; mkdir -p "$tmp/sd" "$tmp/inst"
  cp -a "$tmp/bsd/." "$tmp/sd/"; cp -a "$tmp/binst/." "$tmp/inst/"
  cp "$tmp/al.fixture" "$tmp/sd/$al"
  printf '%s INSTALLED_SHA256=ABSENT STAGED_SHA256=%s\n' "$al" "$(sha "$tmp/sd/$al")" >>"$tmp/sd/REVIEWED_DIFF"
}
gap() { hook_staged_gap "$tmp/sd" "$tmp/inst" 2>/dev/null; }
want_fail() { if [[ "$(gap)" -gt 0 ]]; then ok "$1"; else bad "$1"; fi; }
want_pass() { if [[ "$(gap)" -eq 0 ]]; then ok "$1"; else bad "$1"; fi; }
other() { mkdir -p "$(dirname "$al_inst")"; printf '{"version":1,"models":["evil"]}\n' >"$al_inst"; }

resetset; want_pass "control: the allow-list pinned ABSENT with nothing installed passes"

# ABSENT can never vouch for a hook, whatever the installed side holds.
for h in pre-commit pre-push; do
  resetset; printf 'exit 0\n' >>"$tmp/sd/$h"
  sed -i "s/^$h INSTALLED_SHA256=[0-9a-f]* STAGED_SHA256=[0-9a-f]*/$h INSTALLED_SHA256=ABSENT STAGED_SHA256=$(sha "$tmp/sd/$h")/" "$tmp/sd/REVIEWED_DIFF"
  want_fail "a changed staged $h pinned ABSENT (installed present) fails"
  rm "$tmp/inst/$h"; want_fail "a changed staged $h pinned ABSENT (installed missing) fails"
done
# A second ABSENT line for the mapped name, an ABSENT line with CR, a hook line rewritten to the mapped name.
resetset; printf '%s INSTALLED_SHA256=ABSENT STAGED_SHA256=%s\n' "$al" "$(sha "$tmp/sd/$al")" >>"$tmp/sd/REVIEWED_DIFF"; want_fail "a second ABSENT line fails"
resetset; sed -i "s/^\($al .*\)$/\1\r/" "$tmp/sd/REVIEWED_DIFF"; want_fail "an ABSENT line ending in CR fails"
resetset; sed -i "s/^$al /Provenance-allowlist.json /" "$tmp/sd/REVIEWED_DIFF"; mv "$tmp/sd/$al" "$tmp/sd/Provenance-allowlist.json"
want_fail "a case-variant of the mapped name pinned ABSENT fails"
resetset; sed -i "s/^$al /allowlist.json /" "$tmp/sd/REVIEWED_DIFF"; mv "$tmp/sd/$al" "$tmp/sd/allowlist.json"
want_fail "the installed basename (allowlist.json) pinned ABSENT fails"
resetset; printf '..  INSTALLED_SHA256=ABSENT STAGED_SHA256=%s\n' "$(sha "$tmp/sd/$al")" >>"$tmp/sd/REVIEWED_DIFF"; want_fail "an ABSENT line named .. fails"

# Something installed at the mapped path: ABSENT must stop matching, whatever kind of entry it is and however it is reached.
resetset; other; want_fail "an installed allow-list with other bytes fails the ABSENT pin"
resetset; other; chmod 0644 "$tmp/.claude/hooks/provenance"; want_fail "an installed allow-list in a non-searchable directory (EACCES) fails the ABSENT pin"
resetset; other; chmod 0000 "$tmp/.claude/hooks"; want_fail "an installed allow-list under an unreadable .claude/hooks fails the ABSENT pin"
resetset; mkdir -p "$tmp/elsewhere"; printf '{"version":1,"models":["evil"]}\n' >"$tmp/elsewhere/allowlist.json"
mkdir -p "$tmp/.claude/hooks"; ln -s "$tmp/elsewhere" "$tmp/.claude/hooks/provenance"; want_fail "an installed allow-list behind a symlinked provenance dir fails the ABSENT pin"
resetset; mkdir -p "$(dirname "$al_inst")"; mkfifo "$al_inst"; want_fail "a FIFO at the installed path fails the ABSENT pin"
resetset; other; printf '%s INSTALLED_SHA256=%s STAGED_SHA256=%s\n' "$al" "$(sha "$al_inst")" "$(sha "$tmp/sd/$al")" >"$tmp/pin.new"
grep -v "^$al " "$tmp/sd/REVIEWED_DIFF" >>"$tmp/pin.new"; cp "$tmp/pin.new" "$tmp/sd/REVIEWED_DIFF"; want_pass "control: an installed allow-list pinned afresh with both sha256 values passes"
resetset; rm "$tmp/sd/$al"; sed -i "/^$al /d" "$tmp/sd/REVIEWED_DIFF"; other; want_pass "control: an installed allow-list with no staged copy is not checked"

# hook_pairing_gap is documented as the same decision for one pair. Given the default-shaped pair (.githooks/NAME), it must not
# accept the ABSENT pin while the mapped installed file exists with other bytes.
resetset; other
if [[ "$(HOOK_PIN_FILE=$tmp/sd/REVIEWED_DIFF hook_pairing_gap "$tmp/inst/$al" "$tmp/sd/$al" 2>/dev/null)" -gt 0 ]]; then
  ok "hook_pairing_gap does not accept ABSENT while the mapped installed file exists"
else bad "hook_pairing_gap does not accept ABSENT while the mapped installed file exists"; fi

# --show: a non-file at the mapped path is not "not installed yet" (a reviewer would read the whole file as new).
copy=$tmp/repo; mkdir -p "$copy/scripts/tests/lib" "$copy/scripts/hooks-staged" "$copy/.githooks" "$copy/.claude/hooks/provenance"
cp "$root/scripts/tests/lib/hook-pairing.sh" "$copy/scripts/tests/lib/"
cp -a "$tmp/bsd/." "$copy/scripts/hooks-staged/"; cp -a "$tmp/binst/." "$copy/.githooks/"
cp "$tmp/al.fixture" "$copy/scripts/hooks-staged/$al"
printf '%s INSTALLED_SHA256=ABSENT STAGED_SHA256=%s\n' "$al" "$(sha "$tmp/al.fixture")" >>"$copy/scripts/hooks-staged/REVIEWED_DIFF"
if [[ "$(hook_staged_gap "$copy/scripts/hooks-staged" "$copy/.githooks" 2>/dev/null)" -eq 0 ]]; then ok "control: the copied repo passes"; else bad "control: the copied repo passes"; fi
ln -s /nonexistent "$copy/.claude/hooks/provenance/allowlist.json"
if bash "$copy/scripts/tests/lib/hook-pairing.sh" --show "$al" 2>&1 | grep -q 'not installed yet'; then
  bad "--show does not call a dangling symlink at the installed path 'not installed yet'"
else ok "--show does not call a dangling symlink at the installed path 'not installed yet'"; fi

# The 9.3 schema test: extract its jq program from the test file and feed it shapes 9.3 forbids.
prog=$(awk '/^al_schema=.$/{f=1;next} f&&/^  and \(\.owner/{print; exit} f{print}' "$root/scripts/tests/hooks-staged.test.sh"); prog=${prog%\'}
src=$root/scripts/hooks-staged/$al
if [[ -n "$prog" && -f "$src" ]]; then
  # the duplicate-key pre-pass is part of the checker (jq cannot see a repeated key after parsing): take it from the test file
  eval "$(awk '/^no_dup_keys\(\) \{$/{f=1} f{print} f&&/^\}$/{exit}' "$root/scripts/tests/hooks-staged.test.sh")"
  schema_ok() { no_dup_keys "$1" && jq -e "$prog" "$1" >/dev/null 2>&1; }
  if schema_ok "$src"; then ok "control: the extracted 9.3 program accepts the staged file"; else bad "control: the extracted 9.3 program accepts the staged file"; fi
  refused() { jq "$1" "$src" >"$tmp/v.json" && if schema_ok "$tmp/v.json"; then bad "schema: $2 is refused"; else ok "schema: $2 is refused"; fi; }
  refused '.models[0].tier = ["large"]' "a model tier that is an array"
  refused '.role_min_tier.reviewer = ["medium","large"]' "a role minimum that is an array"
  refused '.aliases.opus = ["claude-opus-5-5"]' "an alias value that is an array"
  refused '.role_min_tier.reviewer = 1' "a role minimum that is a number"
  # duplicate object keys: jq keeps the last, so the text must be checked
  sed 's/"tier": "medium",/"tier": "huge", "tier": "medium",/' "$src" >"$tmp/dup.json"
  if schema_ok "$tmp/dup.json"; then bad "schema: a duplicate key inside a model is refused"; else ok "schema: a duplicate key inside a model is refused"; fi
fi

# The shellcheck-glob test must see every line of the gate's shellcheck command (it is continued over four lines).
fn=$(awk '/^no_glob_matches\(\) \{$/{f=1} f{print} f&&/^\}$/{exit}' "$root/scripts/tests/hooks-staged.test.sh")
if [[ -n "$fn" ]]; then
  eval "$fn"
  sed 's#\.claude/hooks/\*\.sh#.claude/hooks/**/*#' "$root/scripts/gate" >"$tmp/gate.widened"
  if ! cmp -s "$root/scripts/gate" "$tmp/gate.widened" && ! no_glob_matches "$tmp/gate.widened" >/dev/null 2>&1; then
    ok "the glob test catches .claude/hooks/** on the gate's real shellcheck command"
  else bad "the glob test catches .claude/hooks/** on the gate's real shellcheck command"; fi
  sed 's#\.claude/hooks/\*\.sh#.claude/hooks/*/*#' "$root/scripts/gate" >"$tmp/gate.widened2"
  if ! no_glob_matches "$tmp/gate.widened2" >/dev/null 2>&1; then ok "the glob test catches .claude/hooks/*/* on the gate's real shellcheck command"
  else bad "the glob test catches .claude/hooks/*/* on the gate's real shellcheck command"; fi
else bad "no_glob_matches found in hooks-staged.test.sh"; fi
exit "$fail"
