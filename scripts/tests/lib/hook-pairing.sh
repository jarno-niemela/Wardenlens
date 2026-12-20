# shellcheck shell=bash
# Shared by scripts/tests/hooks-staged.test.sh and the adversarial tests of it. Sourced, never run (except `--show`/`--sha`).
#
# Every staged enforcement file (scripts/hooks-staged/* minus README.md and REVIEWED_DIFF) is checked by ONE code path,
# hook_staged_gap (SEC-10, SEC-11). What a staged hook may differ by from the installed one cannot be decided by text: shell
# additions (`exit 0`), moved blocks and moved loop headers all disable a check without touching an installed line. So the
# decision is a pin on RAW BYTES, nothing normalised. A file F passes iff
#     - it is byte-identical to .githooks/F (the owner has installed it: the pin is moot), or
#     - scripts/hooks-staged/REVIEWED_DIFF has a line `F INSTALLED_SHA256=<hex> STAGED_SHA256=<hex>` whose values both match.
#   One name is mapped elsewhere (hook_installed_map: provenance-allowlist.json is installed as
#   .claude/hooks/provenance/allowlist.json, ADR 0014 9.3) and may be pinned `INSTALLED_SHA256=ABSENT` while nothing exists at
#   its installed path (staged, not yet installed); ABSENT is refused for every other name and once anything exists there.
#   A file with no installed counterpart, an unpinned file, a pin for an absent file and a malformed, duplicate or
#   unknown-key pin line all fail. hook_pairing_gap INSTALLED STAGED is the same decision for one pair (pin named by
#   basename(INSTALLED)); it prints 0 on a pass and a number above 0 otherwise.
# Changing any pin needs a verifier review of the FULL `scripts/tests/lib/hook-pairing.sh --show [FILE]` output (a `diff -u`
# with context of installed vs staged; a pre-commit/pre-push change is a privilege change). `--sha` prints, in pin format, every
# file that is NOT byte-identical (the identical ones are noted on stderr: they need no pin).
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

# hook_installed_map: the staged names whose installed counterpart is NOT .githooks/<name> (ADR 0014 9.3), as
# `NAME=path relative to the repository root`. The root is the parent of the installed directory (INSTALLEDDIR). Only these
# names may be pinned with the marker ABSENT (see hook_pins_parse): a staged file waiting for its FIRST install.
declare -gA hook_installed_map=(
  [provenance-allowlist.json]=.claude/hooks/provenance/allowlist.json
)

# hook_enoent PATH: 0 iff a lookup of PATH really gives ENOENT: nothing exists at PATH (not even a dangling symlink) and the
# nearest existing ancestor is a searchable directory. `-e` and `-L` are also false on EACCES (a non-searchable parent) and on
# ENOTDIR, which are NOT absence, so those return 1 (fails closed). A relative PATH is read from the current directory.
hook_enoent() {
  local p=$1
  while [[ ! -e "$p" && ! -L "$p" ]]; do
    [[ "$p" == / || "$p" == . ]] && return 1
    p=$(dirname -- "$p")
  done
  [[ "$p" != "$1" && -d "$p" && -x "$p" ]]
}

# hook_installed_path INSTALLEDDIR NAME: where the installed counterpart of the staged file NAME lives.
hook_installed_path() {
  if [[ -n "${hook_installed_map[$2]:-}" ]]; then printf '%s/%s' "$(dirname -- "$1")" "${hook_installed_map[$2]}"; else printf '%s/%s' "$1" "$2"; fi
}

# Files of scripts/hooks-staged/ that are not enforcement files. The exclusion list lives HERE, in the checking code, never
# in the pin file: a pin file cannot exclude a file from the check.
hook_staged_excluded=(README.md REVIEWED_DIFF)

# hook_staged_list DIR: the entries of DIR (dotfiles, directories included) minus the exclusion list, one per line, sorted,
# and only names matching ^[A-Za-z0-9._-]+$ (so a name can never hold a newline and split into two entries; every other
# name is counted by hook_staged_bad_entries). Returns 1 if DIR cannot be read. The set comes from the directory, never
# from the pin file. An empty set is a valid result (status 0).
hook_staged_list() {
  local d=$1
  [[ -d "$d" && -r "$d" && -x "$d" ]] || return 1
  local - e x ex skip LC_ALL=C
  shopt -s dotglob nullglob
  for e in "$d"/*; do
    x=${e##*/}; skip=0
    for ex in "${hook_staged_excluded[@]}"; do if [[ "$x" == "$ex" ]]; then skip=1; fi; done
    if [[ "$skip" -eq 0 && "$x" =~ ^[A-Za-z0-9._-]+$ ]]; then printf '%s\n' "$x"; fi
  done
  return 0
}

# hook_staged_bad_entries DIR: prints how many entries of DIR cannot be checked and so are problems: a non-excluded entry
# whose name is not ^[A-Za-z0-9._-]+$, any symlink (a symlink to the installed hook included: the staged set is regular
# files), and an excluded name (README.md, REVIEWED_DIFF) that is not a regular file.
hook_staged_bad_entries() {
  local - e x ex excl n=0 LC_ALL=C
  shopt -s dotglob nullglob
  for e in "$1"/*; do
    x=${e##*/}; excl=0
    for ex in "${hook_staged_excluded[@]}"; do if [[ "$x" == "$ex" ]]; then excl=1; fi; done
    if [[ -L "$e" ]]; then n=$((n + 1))
    elif [[ "$excl" -eq 1 ]]; then if [[ ! -f "$e" ]]; then n=$((n + 1)); fi
    elif [[ ! "$x" =~ ^[A-Za-z0-9._-]+$ ]]; then n=$((n + 1)); fi
  done
  echo "$n"
}

# hook_pins_parse PINFILE: prints "NAME INSTALLED STAGED" per pin, and returns 0, iff the whole file is well formed. A pin is
# exactly `NAME INSTALLED_SHA256=<64 lower-case hex> STAGED_SHA256=<64 lower-case hex>`; the only other lines allowed are
# blank lines and lines starting with `#`. An unknown key, a duplicate NAME, a malformed hex value, CRLF, stray spaces or a
# NAME with a `/` make the whole file invalid (returns 1, so nothing is pinned). The marker ABSENT is valid only for a NAME
# in hook_installed_map: ABSENT for any other name (a hook included) makes the whole file invalid too.
hook_pins_parse() {
  local line seen=$'\n' out=''
  local re='^([A-Za-z0-9._-]+) INSTALLED_SHA256=([0-9a-f]{64}|ABSENT) STAGED_SHA256=([0-9a-f]{64})$'
  [[ -f "$1" && -r "$1" ]] || return 1
  while IFS= read -r line || [[ -n "$line" ]]; do
    [[ -z "$line" || "$line" == '#'* ]] && continue
    [[ "$line" =~ $re ]] || return 1
    [[ "${BASH_REMATCH[2]}" != ABSENT || -n "${hook_installed_map[${BASH_REMATCH[1]}]:-}" ]] || return 1
    [[ "$seen" == *$'\n'"${BASH_REMATCH[1]}"$'\n'* ]] && return 1
    seen+="${BASH_REMATCH[1]}"$'\n'
    out+="${BASH_REMATCH[1]} ${BASH_REMATCH[2]} ${BASH_REMATCH[3]}"$'\n'
  done <"$1"
  printf '%s' "$out"
}

# hook_pins_match_in PINFILE INSTALLED STAGED [NAME [INSTALLEDDIR]]: 0 iff PINFILE is well formed and has an entry for NAME (default
# basename(INSTALLED)) whose INSTALLED and STAGED raw sha256 both match the two files. An entry whose INSTALLED value is the
# marker ABSENT ("staged, not yet installed", only for a name in hook_installed_map) matches iff nothing exists at INSTALLED and
# at the MAPPED installed path of NAME (hook_installed_path INSTALLEDDIR NAME; INSTALLEDDIR defaults to dirname(INSTALLED)),
# each checked by hook_enoent (not even a dangling symlink, and a parent that cannot be searched is no absence), and the STAGED
# sha256 matches: the moment any file appears there the pin stops matching, so
# it can never vouch for an installed file. Whatever the installed file then holds, it must be byte-identical or pinned afresh.
hook_pins_match_in() {
  local pins name pi ps si ss mapped
  pins=$(hook_pins_parse "$1") || return 1
  name=${4:-${2##*/}}   # the trusted installed side names the pin; the staged path may be a temp copy
  while read -r n pi ps; do
    [[ "$n" == "$name" ]] || continue
    if [[ "$pi" == ABSENT ]]; then
      [[ -n "${hook_installed_map[$name]:-}" ]] || return 1
      mapped=$(hook_installed_path "${5:-$(dirname -- "$2")}" "$name")
      hook_enoent "$2" && hook_enoent "$mapped" || return 1
      ss=$(sha256sum <"$3" 2>/dev/null | cut -d' ' -f1)
      [[ -n "$ss" && "$ss" == "$ps" ]]
      return
    fi
    si=$(sha256sum <"$2" 2>/dev/null | cut -d' ' -f1); ss=$(sha256sum <"$3" 2>/dev/null | cut -d' ' -f1)
    [[ -n "$si" && -n "$ss" && "$si" == "$pi" && "$ss" == "$ps" ]]
    return
  done <<<"$pins"
  return 1
}

# hook_pins_match INSTALLED STAGED: the pin of basename(INSTALLED) in hook_pin_file matches both files.
hook_pins_match() { hook_pins_match_in "$(hook_pin_file)" "$1" "$2" "" "$(dirname -- "$1")"; }

# hook_staged_gap [STAGEDDIR [INSTALLEDDIR [PINFILE]]]: THE check, one code path for every staged file. Prints the number of
# problems (0 = pass). For every file F listed by hook_staged_list:
#   - the installed counterpart INSTALLEDDIR/F must be a regular file, else a problem;
#   - F passes iff it is byte-identical to INSTALLEDDIR/F, or PINFILE pins F and both raw sha256 values match;
# plus: every entry hook_staged_bad_entries counts; PINFILE must parse (even when every file is identical); every pin must
# name a listed file. A pin for a file that IS byte-identical to its installed counterpart is STALE: noted on stderr, never
# a failure, so installing the staged hooks does not break the check. A staged dir that does not exist passes (the owner
# may delete the staged copies after installing them, pin file included); one that exists but is not a readable directory
# fails. Defaults: the repository's scripts/hooks-staged, .githooks and scripts/hooks-staged/REVIEWED_DIFF.
# HOOK_PIN_FILE is ignored.
hook_staged_gap() {
  local here sd id pf list pins n pi ps f ip problems=0
  here=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
  sd=${1:-$here/scripts/hooks-staged}; id=${2:-$here/.githooks}; pf=${3:-$sd/REVIEWED_DIFF}
  if [[ ! -e "$sd" && ! -L "$sd" ]]; then echo 0; return 0; fi
  list=$(hook_staged_list "$sd") || { echo 1; return 0; }
  problems=$(hook_staged_bad_entries "$sd")
  if pins=$(hook_pins_parse "$pf"); then
    while read -r n pi ps; do
      [[ -z "$n" ]] && continue
      if ! grep -qxF -- "$n" <<<"$list"; then problems=$((problems + 1))
      elif ip=$(hook_installed_path "$id" "$n") && [[ -f "$ip" && ! -L "$sd/$n" ]] && cmp -s "$ip" "$sd/$n"; then echo "note: stale pin for $n (byte-identical to the installed file; remove it in a later change)" >&2
      fi
    done <<<"$pins"
  else
    problems=$((problems + 1))
  fi
  while IFS= read -r f; do
    [[ -z "$f" ]] && continue
    ip=$(hook_installed_path "$id" "$f")
    if [[ -L "$sd/$f" ]]; then problems=$((problems + 1)); continue; fi
    if [[ ! -f "$ip" ]]; then
      # no installed regular file: a problem, except a mapped name pinned ABSENT while nothing at all exists at its path
      if [[ -z "${hook_installed_map[$f]:-}" ]] || ! hook_pins_match_in "$pf" "$ip" "$sd/$f" "$f" "$id"; then problems=$((problems + 1)); fi
      continue
    fi
    if cmp -s "$ip" "$sd/$f"; then continue; fi
    hook_pins_match_in "$pf" "$ip" "$sd/$f" "$f" "$id" || problems=$((problems + 1))
  done <<<"$list"
  echo "$problems"
}

# hook_fixture_set SD INST: builds, in the (new, empty) directories SD and INST, a staged set that does NOT depend on the
# install state of the repository: INST is a copy of the installed hooks directory; SD holds pre-commit and pre-push (the
# repository's staged file when it exists, else the installed one), README.md, and a REVIEWED_DIFF pinning both. A staged
# file byte-identical to its installed one is given one forced extra comment line after the shebang (so a truncation of its tail is still a real change), so every fixture pair is NON-identical and
# pinned. Tests that need a non-identical or pinned pair use this, never the live files, so they hold before an install,
# after it, and after the staged directory is deleted.
hook_fixture_set() {
  local here n src
  here=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
  mkdir -p "$1" "$2"
  cp -a "$here/.githooks/." "$2/"
  : >"$1/README.md"; : >"$1/REVIEWED_DIFF"
  for n in pre-commit pre-push; do
    src=$here/scripts/hooks-staged/$n
    [[ -f "$src" && ! -L "$src" ]] || src=$here/.githooks/$n
    cp "$src" "$1/$n"
    if cmp -s "$1/$n" "$2/$n"; then sed -i '1a # fixture: forced difference' "$1/$n"; fi
    printf '%s INSTALLED_SHA256=%s STAGED_SHA256=%s\n' "$n" "$(sha256sum <"$2/$n" | cut -d' ' -f1)" "$(sha256sum <"$1/$n" | cut -d' ' -f1)" >>"$1/REVIEWED_DIFF"
  done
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
# `--sha` prints, in pin format, the raw sha256 values of every staged file that is not byte-identical to its installed one.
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
        ip=$(hook_installed_path "$id" "$n")
        shown=1; echo "=== $n"
        if [[ -f "$ip" ]]; then diff -u "$ip" "$sd/$n" || true
        elif [[ -n "${hook_installed_map[$n]:-}" ]] && hook_enoent "$ip"; then echo "(not installed yet: the whole staged file is new)"; diff -u /dev/null "$sd/$n" || true
        else echo "(the installed file $ip is missing or not a regular file: review it before anything is pinned)"; diff -u /dev/null "$sd/$n" || true; fi
      done <<<"$pins"
      [[ "$shown" -eq 1 ]] || { echo "$0: no pinned file${2:+ named $2}" >&2; exit 1; } ;;
    --sha)
      list=$(hook_staged_list "$sd") || { echo "$0: cannot list $sd" >&2; exit 1; }
      while IFS= read -r f; do
        [[ -z "$f" ]] && continue
        ip=$(hook_installed_path "$id" "$f")
        if [[ -n "${hook_installed_map[$f]:-}" ]] && hook_enoent "$ip"; then
          echo "$f INSTALLED_SHA256=ABSENT STAGED_SHA256=$(sha256sum <"$sd/$f" | cut -d' ' -f1)"; continue
        fi
        [[ -f "$ip" ]] || { echo "$0: no installed counterpart for $f" >&2; exit 1; }
        if cmp -s "$ip" "$sd/$f"; then echo "$0: $f is byte-identical to the installed one: needs no pin" >&2; continue; fi
        echo "$f INSTALLED_SHA256=$(sha256sum <"$ip" | cut -d' ' -f1) STAGED_SHA256=$(sha256sum <"$sd/$f" | cut -d' ' -f1)"
      done <<<"$list" ;;
    *) echo "usage: $0 --show [FILE] | --sha" >&2; exit 2 ;;
  esac
fi
