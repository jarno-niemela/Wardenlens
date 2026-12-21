#!/usr/bin/env bash
# Adversarial tests (#366 install, PR #775 round 1): the REAL installed allow-list (.claude/hooks/provenance/allowlist.json)
# against the REAL staged copy and REVIEWED_DIFF. Every mutation is made on copies in a temp tree shaped like the repository
# (ROOT/.githooks, ROOT/.claude/hooks/provenance/allowlist.json, ROOT/sd); nothing in the repository is written.
set -uo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
tmp=$(mktemp -d); trap 'chmod -R u+rwx "$tmp" 2>/dev/null; rm -rf "$tmp"' EXIT
fail=0
ok()  { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }
unset HOOK_PIN_FILE
# shellcheck disable=SC1091 # sourced helper
source "$root/scripts/tests/lib/hook-pairing.sh"
al=provenance-allowlist.json
rel=.claude/hooks/provenance/allowlist.json
real_inst=$root/$rel
real_staged=$root/scripts/hooks-staged/$al
if [[ ! -f "$real_inst" || ! -f "$real_staged" ]]; then echo "ok   skipped: allow-list not installed or not staged"; exit 0; fi

r=$tmp/r
inst() { printf '%s/%s' "$r" "$rel"; }
copyset() {
  chmod -R u+rwx "$r" 2>/dev/null; rm -rf "$r"; mkdir -p "$r/.claude/hooks/provenance"
  cp -a "$root/.githooks" "$r/.githooks"; cp -a "$root/scripts/hooks-staged" "$r/sd"; cp "$real_inst" "$(inst)"
}
gap() { hook_staged_gap "$r/sd" "$r/.githooks" 2>/dev/null; }
want_fail() { if [[ "$(gap)" -gt 0 ]]; then ok "$1"; else bad "$1"; fi; }
want_pass() { if [[ "$(gap)" -eq 0 ]]; then ok "$1"; else bad "$1"; fi; }

copyset; want_pass "control: a copy of the real installed + staged set passes"

# A one-byte change to the INSTALLED side must fail: the ABSENT pin cannot vouch for a present file.
copyset; f=$(inst); b=$(od -An -tx1 -j10 -N1 "$f" | tr -d ' ')
printf '%b' "\\x$(printf '%02x' $((0x$b ^ 1)))" | dd of="$f" bs=1 seek=10 conv=notrunc status=none
want_fail "a one-bit flip in the installed allow-list fails"
copyset; printf '\n' >>"$(inst)"; want_fail "an extra trailing newline on the installed allow-list fails"
copyset; head -c -1 "$real_inst" >"$(inst)"; want_fail "the installed allow-list truncated by one byte fails"
copyset; : >"$(inst)"; want_fail "an empty installed allow-list fails"
copyset; sed -i 's/"medium"/"large"/' "$(inst)"; want_fail "an installed allow-list with a tier widened fails"
copyset; sed -i 's/"implementer"/"reviewer"/' "$r/sd/$al"; want_fail "a staged copy changed while the installed one is not fails"
# hook_pairing_gap, the one-pair form, with the real files.
if [[ "$(HOOK_PIN_FILE="$root/scripts/hooks-staged/REVIEWED_DIFF" hook_pairing_gap "$real_inst" "$real_staged" 2>/dev/null)" -eq 0 ]]; then
  ok "hook_pairing_gap accepts the real installed/staged pair"; else bad "hook_pairing_gap accepts the real installed/staged pair"; fi
copyset; printf ' ' >>"$(inst)"
if [[ "$(HOOK_PIN_FILE="$r/sd/REVIEWED_DIFF" hook_pairing_gap "$(inst)" "$r/sd/$al" 2>/dev/null)" -gt 0 ]]; then
  ok "hook_pairing_gap refuses a one-byte change to the installed allow-list"; else bad "hook_pairing_gap refuses a one-byte change to the installed allow-list"; fi

# ADR 0014 9.3 and scripts/hooks-staged/README.md: "The owner deletes the ABSENT line from REVIEWED_DIFF in the install
# commit", because "a stale ABSENT line left behind could accept a later deletion of the installed file".
copyset; rm "$(inst)"; want_fail "after the install, deleting the installed allow-list fails the check (no live ABSENT pin)"
copyset; rm -r "$r/.claude/hooks/provenance"; want_fail "after the install, deleting the provenance directory fails the check"
if grep -q "^$al INSTALLED_SHA256=ABSENT " "$root/scripts/hooks-staged/REVIEWED_DIFF"; then
  bad "the allow-list is installed, so REVIEWED_DIFF holds no ABSENT line for it (ADR 0014 9.3)"
else ok "the allow-list is installed, so REVIEWED_DIFF holds no ABSENT line for it (ADR 0014 9.3)"; fi

# Other suites run this file on a copy of scripts/ outside any checkout (hooks-staged-268-r2.adv.sh): no index to read there.
if [[ "$(git -C "$root" rev-parse --show-toplevel 2>/dev/null)" != "$root" ]]; then mode=skip; else
mode=$(git -C "$root" ls-files -s -- "$rel" | cut -d' ' -f1); fi
if [[ "$mode" == skip ]]; then ok "skipped: the committed mode check needs a git checkout"
elif [[ "$mode" == 100644 ]]; then ok "the installed allow-list is committed as a regular non-executable file (100644)"; else bad "the installed allow-list is committed as a regular non-executable file (got '$mode')"; fi
if cmp -s "$real_inst" "$real_staged"; then ok "the installed allow-list is byte-identical to the staged one"; else bad "the installed allow-list is byte-identical to the staged one"; fi
o=$("$root/scripts/tests/lib/hook-pairing.sh" --sha 2>/dev/null)
if grep -q "^$al " <<<"$o"; then bad "--sha prints no line for the installed, identical allow-list"; else ok "--sha prints no line for the installed, identical allow-list"; fi
exit "$fail"
