#!/usr/bin/env bash
# Adversarial tests (#128 round 5) of the raw-byte pin in hook_pairing_gap (scripts/tests/lib/hook-pairing.sh): nothing
# but the pinned bytes (or a byte-identical pair) may pass, whatever the pin file looks like, and the test that runs the
# pin cannot be redirected to a different pin file. Mutants, pin files and copies live in a temp dir only.
set -uo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
installed=$root/.githooks/pre-push
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
# The staged hook, or the installed one when the staged dir is gone; with a forced extra line when it is byte-identical to the
# installed one (after an install), so that every case below sees a NON-identical pair whatever the install state.
mkdir -p "$tmp/fx"; staged=$tmp/fx/pre-push
if [[ -f "$root/scripts/hooks-staged/pre-push" ]]; then cp "$root/scripts/hooks-staged/pre-push" "$staged"; else cp "$installed" "$staged"; fi
if cmp -s "$staged" "$installed"; then sed -i '1a # fixture: forced difference' "$staged"; fi
fail=0
ok()  { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }
unset HOOK_PIN_FILE
# shellcheck disable=SC1091 # sourced helper
source "$root/scripts/tests/lib/hook-pairing.sh"
si=$(sha256sum <"$installed" | cut -d' ' -f1); ss=$(sha256sum <"$staged" | cut -d' ' -f1)
printf 'pre-push INSTALLED_SHA256=%s STAGED_SHA256=%s\n' "$si" "$ss" >"$tmp/pin.fixture"
gap() { HOOK_PIN_FILE=$tmp/pin.fixture hook_pairing_gap "$1" "$2" 2>/dev/null; }
pass() { [[ "$(gap "$1" "$2")" -eq 0 ]]; }

if pass "$installed" "$staged"; then ok "control: the pinned pair passes"; else bad "control: the pinned pair passes"; fi

# A mutant that disables every refusal; its sha is what an attacker would like to see accepted.
{ head -n1 "$staged"; echo 'exit 0'; tail -n +2 "$staged"; } >"$tmp/mutant"
sm=$(sha256sum <"$tmp/mutant" | cut -d' ' -f1)

# Pin files with every parse quirk: none may accept the mutant, none may accept anything for a malformed pin.
pinfile() { printf '%b' "$2" >"$tmp/pin.$1"; echo "$tmp/pin.$1"; }
try_pin() {  # NAME CONTENT INSTALLED STAGED WANT(pass|fail)
  local f r
  f=$(pinfile "$1" "$2")
  if [[ "$(HOOK_PIN_FILE=$f hook_pairing_gap "$3" "$4")" -eq 0 ]]; then r=pass; else r=fail; fi
  if [[ "$r" == "$5" ]]; then ok "pin file $1: $5"; else bad "pin file $1: want $5, got $r"; fi
}
try_pin crlf "pre-push INSTALLED_SHA256=$si STAGED_SHA256=$ss\r\n" "$installed" "$staged" fail
try_pin trailing-space "pre-push INSTALLED_SHA256=$si STAGED_SHA256=$ss \n" "$installed" "$staged" fail
try_pin leading-space " pre-push INSTALLED_SHA256=$si STAGED_SHA256=$ss\n" "$installed" "$staged" fail
try_pin upper-hex "pre-push INSTALLED_SHA256=${si^^} STAGED_SHA256=${ss^^}\n" "$installed" "$staged" fail
try_pin short "pre-push INSTALLED_SHA256=${si:0:63} STAGED_SHA256=${ss:0:63}\n" "$installed" "$staged" fail
try_pin long "pre-push INSTALLED_SHA256=${si}0 STAGED_SHA256=${ss}0\n" "$installed" "$staged" fail
try_pin swapped "pre-push INSTALLED_SHA256=$ss STAGED_SHA256=$si\n" "$installed" "$staged" fail
try_pin empty "" "$installed" "$staged" fail
try_pin only-installed "pre-push INSTALLED_SHA256=$si\n" "$installed" "$staged" fail
try_pin dup-mutant-second "pre-push INSTALLED_SHA256=$si STAGED_SHA256=$ss\npre-push INSTALLED_SHA256=$si STAGED_SHA256=$sm\n" "$installed" "$tmp/mutant" fail
try_pin dup-mutant-first-commented "#pre-push INSTALLED_SHA256=$si STAGED_SHA256=$sm\npre-push INSTALLED_SHA256=$si STAGED_SHA256=$ss\n" "$installed" "$tmp/mutant" fail
try_pin no-newline "pre-push INSTALLED_SHA256=$si STAGED_SHA256=$ss" "$installed" "$staged" pass
try_pin unknown-key "pre-push INSTALLED_SHA256=$si STAGED_SHA256=$ss EXTRA=1\n" "$installed" "$staged" fail
try_pin old-format "INSTALLED_SHA256=$si\nSTAGED_SHA256=$ss\n" "$installed" "$staged" fail
try_pin other-name "pre-commit INSTALLED_SHA256=$si STAGED_SHA256=$ss\n" "$installed" "$staged" fail
if [[ "$(HOOK_PIN_FILE=$tmp hook_pairing_gap "$installed" "$staged")" -eq 0 ]]; then bad "a pin path that is a directory fails"; else ok "a pin path that is a directory fails"; fi

# The identical-files shortcut: a symlink or hardlink to the installed hook is the installed hook (no weakening); a
# symlink to the mutant is the mutant.
ln -s "$installed" "$tmp/sym-installed"; ln "$tmp/mutant" "$tmp/hard-mutant" 2>/dev/null || cp "$tmp/mutant" "$tmp/hard-mutant"
ln -s "$tmp/mutant" "$tmp/sym-mutant"
if pass "$installed" "$tmp/sym-installed"; then ok "a symlink to the installed hook is identical"; else bad "a symlink to the installed hook is identical"; fi
if pass "$installed" "$tmp/sym-mutant"; then bad "a symlink to a mutant is rejected"; else ok "a symlink to a mutant is rejected"; fi
if pass "$installed" "$tmp/hard-mutant"; then bad "a hardlinked mutant is rejected"; else ok "a hardlinked mutant is rejected"; fi
# A missing staged file, a missing installed file, both missing, a directory: never a pass.
if pass "$installed" "$tmp/nonexistent"; then bad "a missing staged hook is rejected"; else ok "a missing staged hook is rejected"; fi
if pass "$tmp/nonexistent" "$staged"; then bad "a missing installed hook is rejected"; else ok "a missing installed hook is rejected"; fi
if pass "$tmp/nonexistent" "$tmp/nonexistent2"; then bad "two missing hooks are rejected"; else ok "two missing hooks are rejected"; fi
mkdir "$tmp/d1" "$tmp/d2"
if pass "$tmp/d1" "$tmp/d2"; then bad "two directories are rejected"; else ok "two directories are rejected"; fi
# A CRLF copy of the staged hook (a checkout with eol conversion) is other bytes.
sed 's/$/\r/' "$staged" >"$tmp/crlf"
if pass "$installed" "$tmp/crlf"; then bad "a CRLF copy of the staged hook is rejected"; else ok "a CRLF copy of the staged hook is rejected"; fi

# HOOK_PIN_FILE in the environment of the whole test: a mutated staged hook with a crafted pin file must still fail
# hooks-staged.test.sh (its own cross-check reads REVIEWED_DIFF directly). Runs on a copy of the scripts only.
copy=$tmp/copy; mkdir -p "$copy/scripts/hooks-staged" "$copy/scripts/tests/lib" "$copy/.githooks"
cp "$installed" "$copy/.githooks/pre-push"; cp "$root/.githooks/pre-commit" "$copy/.githooks/pre-commit"
cp "$root/scripts/tests/lib/hook-pairing.sh" "$copy/scripts/tests/lib/"
cp -a "$root/scripts/hooks-staged/." "$copy/scripts/hooks-staged/" 2>/dev/null || true
cp "$tmp/mutant" "$copy/scripts/hooks-staged/pre-push"
printf 'pre-push INSTALLED_SHA256=%s STAGED_SHA256=%s\n' "$si" "$sm" >"$tmp/evil-pin"
if [[ "$(HOOK_PIN_FILE=$tmp/evil-pin hook_pairing_gap "$copy/.githooks/pre-push" "$copy/scripts/hooks-staged/pre-push")" -eq 0 ]]; then
  echo "note: HOOK_PIN_FILE redirects the pairing check itself (the cross-check against REVIEWED_DIFF must catch it)"
fi
if diff <(grep -vE '^(#|$)' "$copy/scripts/hooks-staged/REVIEWED_DIFF") \
        <(HOOK_PIN_FILE=$tmp/evil-pin bash "$copy/scripts/tests/lib/hook-pairing.sh" --sha) >/dev/null; then
  bad "the REVIEWED_DIFF cross-check fails for a mutant even with HOOK_PIN_FILE set"
else
  ok "the REVIEWED_DIFF cross-check fails for a mutant even with HOOK_PIN_FILE set"
fi
exit $fail
