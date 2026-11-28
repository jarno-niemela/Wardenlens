# shellcheck shell=bash
# Shared by scripts/tests/hooks-staged.test.sh and the adversarial tests of it. Sourced, never run.
#
# The staged pre-push is the installed one plus added lines; the only change to an existing line is the DETAIL argument of
# a refusal (#128: `ref:$idx`, never a ref name or a workflow path). hook_pairing_gap checks that POSITIONALLY and against
# an ALLOW-LIST:
#   - the installed (trusted) hook is normalised with the loose rule: the detail of a `refuse "msg" "detail"` call is
#     replaced by DETAIL, whatever it is;
#   - the staged hook is normalised ONLY where its detail is exactly `"ref:$idx"` or `"ref:$idx at $rsha"` and the refusal
#     is followed by nothing but one of the line endings the installed hook has (none, ` ;;`, `; fi`, `; fi ;;`);
#   - the two whole files are then diffed: any `-` line fails. A changed condition, a line moved elsewhere (a dead function),
#     code after the detail (`| true ""`, `& #"`, `; exit 0; : ""`) or any other detail leaves the staged line unnormalised,
#     so the installed line has no twin at its position and shows as a `-` line;
#   - the staged hook may add lines, but not a second definition of `refuse`;
#   - and ANY added line must be one the verifiers reviewed: the normalised diff (its `-` and `+` lines, no hunk headers,
#     LC_ALL=C) is pinned by sha256 in scripts/hooks-staged/REVIEWED_DIFF. Either the files are identical (the owner has installed
#     the staged hook) or the normalised diff is empty or its sha256 equals the pin; anything else fails, whatever the added shell does (an `if false`
#     wrap, `continue`, `function refuse`, a trap, an alias, a variable overridden: shell additions cannot be
#     allow-listed by text, so none is trusted that was not reviewed). Changing the pin needs a verifier review of the FULL
#     diff: print it with `scripts/tests/lib/hook-pairing.sh --show`.

# hook_norm_installed: the trusted hook, every refusal's detail replaced by DETAIL.
hook_norm_installed() { sed -E 's/^(.*refuse "[^"]*") ".*"(.*)$/\1 DETAIL\2/'; }

# hook_norm_staged: only the exact allow-listed details, only at the end of the line.
# shellcheck disable=SC2016 # the pattern is literal shell text
hook_norm_staged() { sed -E 's/^(.*refuse "[^"]*") "ref:\$idx( at \$rsha)?"( ;;|; fi ;;|; fi)?$/\1 DETAIL\3/'; }

# hook_diff INSTALLED STAGED: the normalised positional diff, only its `-` and `+` lines.
hook_diff() {
  LC_ALL=C diff --old-line-format='-%L' --new-line-format='+%L' --unchanged-line-format='' \
    <(hook_norm_installed <"$1") <(hook_norm_staged <"$2") || true
}

# hook_pin_file: the file that holds REVIEWED_DIFF_SHA256 (HOOK_PIN_FILE overrides it, for tests of the check itself).
hook_pin_file() {
  local here
  here=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
  printf '%s' "${HOOK_PIN_FILE:-$here/scripts/hooks-staged/REVIEWED_DIFF}"
}

# hook_diff_matches_pin INSTALLED STAGED: 0 when the diff is empty or its sha256 is the pinned one.
hook_diff_matches_pin() {
  local d pin sha
  d=$(hook_diff "$1" "$2"; echo x)
  [[ "$d" == x ]] && return 0
  pin=$(sed -n 's/^REVIEWED_DIFF_SHA256=\([0-9a-f]\{64\}\)$/\1/p' "$(hook_pin_file)" 2>/dev/null | head -n1)
  [[ -n "$pin" ]] || return 1
  sha=$(hook_diff "$1" "$2" | sha256sum | cut -d' ' -f1)
  [[ "$sha" == "$pin" ]]
}

# hook_pairing_gap INSTALLED STAGED: prints the number of problems (0 = accepted).
hook_pairing_gap() {
  local gone defs_i defs_s
  # The owner installed the staged hook: nothing to pair, nothing to pin.
  if cmp -s "$1" "$2"; then echo 0; return 0; fi
  gone=$(diff -u <(hook_norm_installed <"$1") <(hook_norm_staged <"$2") | grep '^-' | grep -vc '^---' || true)
  defs_i=$(grep -cE '^[[:space:]]*refuse[[:space:]]*\(\)' "$1" || true)
  defs_s=$(grep -cE '(^|[;&|{][[:space:]]*)refuse[[:space:]]*\(\)' "$2" || true)
  if [[ "$defs_s" -ne "$defs_i" ]]; then gone=$((gone + 1)); fi
  if ! hook_diff_matches_pin "$1" "$2"; then gone=$((gone + 1)); fi
  echo "$gone"
}

# Run directly: `hook-pairing.sh --show` prints the pinned diff, `--sha` its sha256 (the value of REVIEWED_DIFF_SHA256).
if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  here=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
  case "${1:-}" in
    --show) hook_diff "$here/.githooks/pre-push" "$here/scripts/hooks-staged/pre-push" ;;
    --sha) hook_diff "$here/.githooks/pre-push" "$here/scripts/hooks-staged/pre-push" | sha256sum | cut -d' ' -f1 ;;
    *) echo "usage: $0 --show | --sha" >&2; exit 2 ;;
  esac
fi
