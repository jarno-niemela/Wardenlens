# shellcheck shell=bash
# Shared by scripts/tests/hooks-staged.test.sh and the adversarial tests of it. Sourced, never run (except `--show`/`--sha`).
#
# Every staged enforcement file (scripts/hooks-staged/* minus README.md and REVIEWED_DIFF) is checked by ONE code path,
# hook_staged_gap (SEC-10, SEC-11). What a staged hook may differ by from the installed one cannot be decided by text: shell
# additions (`exit 0`), moved blocks and moved loop headers all disable a check without touching an installed line. So the
# decision is a pin on RAW BYTES, nothing normalised. A file F passes iff
#     - it is byte-identical to .githooks/F (the owner has installed it: the pin is moot), or
#     - scripts/hooks-staged/REVIEWED_DIFF has a line `F INSTALLED_SHA256=<hex> STAGED_SHA256=<hex>` whose values both match.
#   A file with no installed counterpart, an unpinned file, a pin for an absent file and a malformed, duplicate or
#   unknown-key pin line all fail. hook_pairing_gap INSTALLED STAGED is the same decision for one pair (pin named by
#   basename(INSTALLED)); it prints 0 on a pass and a number above 0 otherwise.
# Changing any pin needs a verifier review of the FULL `scripts/tests/lib/hook-pairing.sh --show [FILE]` output (a `diff -u`
# with context of installed vs staged; a pre-commit/pre-push change is a privilege change). `--sha` prints every current
# value in pin format.
#
# The normalised positional comparison below (installed side: every refusal detail replaced by DETAIL; staged side: only the
# exact details "ref:$idx" and "ref:$idx at $rsha" replaced; diff of the whole files, any `-` line is a problem; a second
# `refuse` definition is a problem) is a DIAGNOSTIC only: it adds to the number hook_pairing_gap prints when the pins differ, to say why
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

# hook_pin_file: the file that holds the pins (HOOK_PIN_FILE overrides it, for tests of hook_pairing_gap itself).
hook_pin_file() {
  local here
  here=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
  printf '%s' "${HOOK_PIN_FILE:-$here/scripts/hooks-staged/REVIEWED_DIFF}"
}

# Files of scripts/hooks-staged/ that are not enforcement files. The exclusion list lives HERE, in the checking code, never
# in the pin file: a pin file cannot exclude a file from the check.
hook_staged_excluded=(README.md REVIEWED_DIFF)

# hook_staged_list DIR: every entry of DIR (dotfiles, directories and symlinks included) minus the exclusion list, one per
# line, sorted. Returns 1 if DIR cannot be read. The set comes from the directory, never from the pin file.
hook_staged_list() {
  local d=$1 e x skip
  [[ -d "$d" && -r "$d" ]] || return 1
  (
    shopt -s dotglob nullglob
    export LC_ALL=C
    for e in "$d"/*; do
      x=${e##*/}; skip=0
      for ex in "${hook_staged_excluded[@]}"; do [[ "$x" == "$ex" ]] && skip=1; done
      [[ "$skip" -eq 0 ]] && printf '%s\n' "$x"
    done
  )
}

# hook_pins_parse PINFILE: prints "NAME INSTALLED STAGED" per pin, and returns 0, iff the whole file is well formed. A pin is
# exactly `NAME INSTALLED_SHA256=<64 lower-case hex> STAGED_SHA256=<64 lower-case hex>`; the only other lines allowed are
# blank lines and lines starting with `#`. An unknown key, a duplicate NAME, a malformed hex value, CRLF, stray spaces or a
# NAME with a `/` make the whole file invalid (returns 1, so nothing is pinned).
hook_pins_parse() {
  local line seen=$'\n' out=''
  local re='^([A-Za-z0-9._-]+) INSTALLED_SHA256=([0-9a-f]{64}) STAGED_SHA256=([0-9a-f]{64})$'
  [[ -f "$1" && -r "$1" ]] || return 1
  while IFS= read -r line || [[ -n "$line" ]]; do
    [[ -z "$line" || "$line" == '#'* ]] && continue
    [[ "$line" =~ $re ]] || return 1
    [[ "$seen" == *$'\n'"${BASH_REMATCH[1]}"$'\n'* ]] && return 1
    seen+="${BASH_REMATCH[1]}"$'\n'
    out+="${BASH_REMATCH[1]} ${BASH_REMATCH[2]} ${BASH_REMATCH[3]}"$'\n'
  done <"$1"
  printf '%s' "$out"
}

# hook_pins_match_in PINFILE INSTALLED STAGED: 0 iff PINFILE is well formed and has an entry for basename(INSTALLED) whose
# INSTALLED and STAGED raw sha256 both match the two files.
hook_pins_match_in() {
  local pins name pi ps si ss
  pins=$(hook_pins_parse "$1") || return 1
  name=${2##*/}   # the trusted installed side names the pin; the staged path may be a temp copy
  while read -r n pi ps; do
    [[ "$n" == "$name" ]] || continue
    si=$(sha256sum <"$2" 2>/dev/null | cut -d' ' -f1); ss=$(sha256sum <"$3" 2>/dev/null | cut -d' ' -f1)
    [[ -n "$si" && -n "$ss" && "$si" == "$pi" && "$ss" == "$ps" ]]
    return
  done <<<"$pins"
  return 1
}

# hook_pins_match INSTALLED STAGED: the pin of basename(INSTALLED) in hook_pin_file matches both files.
hook_pins_match() { hook_pins_match_in "$(hook_pin_file)" "$1" "$2"; }

# hook_staged_gap [STAGEDDIR [INSTALLEDDIR [PINFILE]]]: THE check, one code path for every staged file. Prints the number of
# problems (0 = pass). For every file F listed by hook_staged_list:
#   - the installed counterpart INSTALLEDDIR/F must be a regular file, else a problem;
#   - F passes iff it is byte-identical to INSTALLEDDIR/F, or PINFILE pins F and both raw sha256 values match;
# and every pin in PINFILE must name a listed file (a pin for an absent file is a problem), and PINFILE must parse.
# Defaults: the repository's scripts/hooks-staged, .githooks and scripts/hooks-staged/REVIEWED_DIFF. HOOK_PIN_FILE is ignored.
hook_staged_gap() {
  local here sd id pf list pins n pi ps f problems=0
  here=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
  sd=${1:-$here/scripts/hooks-staged}; id=${2:-$here/.githooks}; pf=${3:-$sd/REVIEWED_DIFF}
  list=$(hook_staged_list "$sd") || { echo 1; return 0; }
  if pins=$(hook_pins_parse "$pf"); then
    while read -r n pi ps; do
      [[ -z "$n" ]] && continue
      grep -qxF -- "$n" <<<"$list" || problems=$((problems + 1))
    done <<<"$pins"
  else
    problems=$((problems + 1))
  fi
  while IFS= read -r f; do
    [[ -z "$f" ]] && continue
    if [[ ! -f "$id/$f" ]]; then problems=$((problems + 1)); continue; fi
    if cmp -s "$id/$f" "$sd/$f"; then continue; fi
    hook_pins_match_in "$pf" "$id/$f" "$sd/$f" || problems=$((problems + 1))
  done <<<"$list"
  echo "$problems"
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

# Run directly: `--show [FILE]` prints `diff -u` (with context) of installed vs staged for every pinned file (or only FILE),
# `--sha` prints, in pin format, the raw sha256 values of every file in the staged set.
if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  here=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
  sd=$here/scripts/hooks-staged; id=$here/.githooks
  case "${1:-}" in
    --show)
      pins=$(hook_pins_parse "$sd/REVIEWED_DIFF") || { echo "$0: $sd/REVIEWED_DIFF is malformed" >&2; exit 1; }
      shown=0
      while read -r n _; do
        [[ -z "$n" ]] && continue
        [[ -z "${2:-}" || "$2" == "$n" ]] || continue
        shown=1; echo "=== $n"; diff -u "$id/$n" "$sd/$n" || true
      done <<<"$pins"
      [[ "$shown" -eq 1 ]] || { echo "$0: no pinned file${2:+ named $2}" >&2; exit 1; } ;;
    --sha)
      list=$(hook_staged_list "$sd") || { echo "$0: cannot list $sd" >&2; exit 1; }
      while IFS= read -r f; do
        [[ -z "$f" ]] && continue
        [[ -f "$id/$f" ]] || { echo "$0: no installed counterpart for $f" >&2; exit 1; }
        echo "$f INSTALLED_SHA256=$(sha256sum <"$id/$f" | cut -d' ' -f1) STAGED_SHA256=$(sha256sum <"$sd/$f" | cut -d' ' -f1)"
      done <<<"$list" ;;
    *) echo "usage: $0 --show [FILE] | --sha" >&2; exit 2 ;;
  esac
fi
