# shellcheck shell=bash
# Shared by scripts/tests/hooks-staged.test.sh and the adversarial tests of it. Sourced, never run (except `--show`/`--sha`).
#
# The staged pre-push is the installed one plus added lines and re-worded refusal details. What the staged hook may differ
# by cannot be decided by text: shell additions, moved blocks and moved loop headers all disable a refusal without touching
# an installed line. So the decision is a pin on RAW BYTES, nothing normalised:
#   hook_pairing_gap INSTALLED STAGED passes (prints 0) iff
#     - the two files are byte-identical (the owner has installed the staged hook: the pins are moot), or
#     - sha256(INSTALLED) and sha256(STAGED) both equal the values pinned in scripts/hooks-staged/REVIEWED_DIFF.
#   Anything else, a one-byte change included, prints a number above 0.
# Changing either pin needs a verifier review of the FULL `scripts/tests/lib/hook-pairing.sh --show` output (a `diff -u`
# with context of installed vs staged). `--sha` prints both current values.
#
# The normalised positional comparison below (installed side: every refusal detail replaced by DETAIL; staged side: only the
# exact details "ref:$idx" and "ref:$idx at $rsha" replaced; diff of the whole files, any `-` line is a problem; a second
# `refuse` definition is a problem) is a DIAGNOSTIC only: it adds to the number printed when the pins differ, to say why
# (hook_pairing_why), and is never a way to pass.

# hook_norm_installed: the trusted hook, every refusal's detail replaced by DETAIL.
hook_norm_installed() { sed -E 's/^(.*refuse "[^"]*") ".*"(.*)$/\1 DETAIL\2/'; }

# hook_norm_staged: only the exact allow-listed details, only at the end of the line.
# shellcheck disable=SC2016 # the pattern is literal shell text
hook_norm_staged() { sed -E 's/^(.*refuse "[^"]*") "ref:\$idx( at \$rsha)?"( ;;|; fi ;;|; fi)?$/\1 DETAIL\3/'; }

# hook_diff INSTALLED STAGED: the normalised positional diff, only its `-` and `+` lines (diagnostic).
hook_diff() {
  LC_ALL=C diff --old-line-format='-%L' --new-line-format='+%L' --unchanged-line-format='' \
    <(hook_norm_installed <"$1") <(hook_norm_staged <"$2") || true
}

# hook_pin_file: the file that holds the two pins (HOOK_PIN_FILE overrides it, for tests of the check itself).
hook_pin_file() {
  local here
  here=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
  printf '%s' "${HOOK_PIN_FILE:-$here/scripts/hooks-staged/REVIEWED_DIFF}"
}

# hook_pins_match INSTALLED STAGED: 0 iff both raw sha256 values are the pinned ones.
hook_pins_match() {
  local pi ps f
  f=$(hook_pin_file)
  pi=$(sed -n 's/^INSTALLED_SHA256=\([0-9a-f]\{64\}\)$/\1/p' "$f" 2>/dev/null | head -n1)
  ps=$(sed -n 's/^STAGED_SHA256=\([0-9a-f]\{64\}\)$/\1/p' "$f" 2>/dev/null | head -n1)
  [[ -n "$pi" && -n "$ps" ]] || return 1
  [[ "$(sha256sum <"$1" | cut -d' ' -f1)" == "$pi" && "$(sha256sum <"$2" | cut -d' ' -f1)" == "$ps" ]]
}

# hook_diagnostic_count INSTALLED STAGED: the number of normalised problems (never a pass path).
hook_diagnostic_count() {
  local gone defs_i defs_s
  gone=$(hook_diff "$1" "$2" | grep -c '^-' || true)
  defs_i=$(grep -cE '^[[:space:]]*refuse[[:space:]]*\(\)' "$1" || true)
  defs_s=$(grep -cE '(^|[;&|{][[:space:]]*)refuse[[:space:]]*\(\)' "$2" || true)
  if [[ "$defs_s" -ne "$defs_i" ]]; then gone=$((gone + 1)); fi
  echo "$gone"
}

# hook_pairing_gap INSTALLED STAGED: prints 0 when accepted, else a number above 0.
hook_pairing_gap() {
  if cmp -s "$1" "$2"; then echo 0; return 0; fi
  if hook_pins_match "$1" "$2"; then echo 0; return 0; fi
  echo $(($(hook_diagnostic_count "$1" "$2") + 1))
}

# hook_pairing_why INSTALLED STAGED: a line saying why the pins differ (for a human).
hook_pairing_why() {
  echo "pins differ: $(hook_diagnostic_count "$1" "$2") normalised problem(s); review: scripts/tests/lib/hook-pairing.sh --show"
}

# Run directly: `--show` prints `diff -u` (with context) of installed vs staged, `--sha` both raw sha256 values in pin format.
if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  here=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
  case "${1:-}" in
    --show) diff -u "$here/.githooks/pre-push" "$here/scripts/hooks-staged/pre-push" || true ;;
    --sha)
      echo "INSTALLED_SHA256=$(sha256sum <"$here/.githooks/pre-push" | cut -d' ' -f1)"
      echo "STAGED_SHA256=$(sha256sum <"$here/scripts/hooks-staged/pre-push" | cut -d' ' -f1)" ;;
    *) echo "usage: $0 --show | --sha" >&2; exit 2 ;;
  esac
fi
