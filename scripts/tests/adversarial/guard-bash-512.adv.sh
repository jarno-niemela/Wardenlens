#!/usr/bin/env bash
# #512 adversarial cases for the merge pin in .claude/hooks/guard-bash.sh. Cases are data passed to
# the hook; nothing here executes them.
# shellcheck disable=SC2016  # single quotes are intentional: cases are literal command text
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
guard=${GUARD:-$root/.claude/hooks/guard-bash.sh}
fail=0

run() { jq -n --arg c "$1" '{tool_input: {command: $c}}' | "$guard" >/dev/null 2>&1; }
allow() { if run "$1"; then echo "ok   allow: $1"; else echo "FAIL should allow: $1"; fail=1; fi; }
deny()  { if run "$1"; then echo "FAIL should deny: $(printf '%q' "$1")"; fail=1; else echo "ok   deny:  $(printf '%q' "$1")"; fi; }

# --- an unquoted ${NAME:?} is field-split: a non-empty value made only of IFS characters expands to
# no word, so a following empty argument becomes the --match-head-commit value and gh merges unpinned.
# IFS itself is always set and non-empty, so ${IFS:?} passes :? and splits to nothing.
deny  "gh pr merge 7 --squash --match-head-commit \${IFS:?} ''"
deny  "gh pr merge 7 --squash --match-head-commit \${sha:?} ''"
deny  'gh pr merge 7 --squash --match-head-commit ${sha:?} ""'
deny  "gh pr merge 7 --squash --match-head-commit \${sha:?}''"
# --- quoted forms stay allowed: no splitting, an empty value aborts the command ------------------
allow 'gh pr merge 7 --squash --match-head-commit "${sha:?}"'
# joined empty quotes are semantically harmless but the tokeniser cannot prove it cheaply: refused
deny  "gh pr merge 7 --squash --match-head-commit \"\${sha:?}\"''"
# single-quoted, escaped, and = forms
deny  "gh pr merge 7 --squash --match-head-commit '\${sha:?}'"
deny  'gh pr merge 7 --squash --match-head-commit \${sha:?}'
deny  'gh pr merge 7 --squash --match-head-commit "\${sha:?}"'
deny  'gh pr merge 7 --squash --match-head-commit=${IFS:?}'
deny  "gh pr merge 7 --squash --match-head-commit=\${sha:?}''"
deny  'gh pr merge 7 --squash --match-head-commit=${sha:?}""'
deny  'gh pr merge 7 --squash --match-head-commit=$"${sha:?}"'
deny  'gh pr merge 7 --squash --match-head-commit ${IFS:?} ""'
allow 'gh pr merge 7 --squash --match-head-commit="${sha:?}"'
allow 'gh pr merge 7 --squash --match-head-commit "${sha:?no-sha}" --delete-branch'
# --- a second flag, the = form and --disable-auto cannot smuggle in an empty or unchecked value ----
deny  "gh pr merge 7 --squash --match-head-commit \"\${sha:?}\" --match-head-commit ''"
deny  'gh pr merge 7 --squash --match-head-commit "${sha:?}" --match-head-commit "$x"'
deny  'gh pr merge 7 --squash --match-head-commit="${sha:?}" --match-head-commit='
deny  "gh pr merge 7 --squash --disable-auto --match-head-commit ''"
deny  'gh pr merge 7 --squash --match-head-commit "${sha:?}$x"'
deny  'gh pr merge 7 --squash --match-head-commit "${sha:?}${x}"'
deny  'gh pr merge 7 --squash --match-head-commit ${sha:?}"$x"'
deny  "gh pr merge 7 --squash --match-head-commit \$'\${sha:?}'"
deny  'gh pr merge 7 --squash --match-head-commit "${sha:?$(id)}"'
deny  'gh pr merge 7 --squash --match-head-commit "${sha:?}" --admin'
deny  'gh pr merge 7 --squash --match-head-commit "${#sha:?}"'
deny  'gh pr merge 7 --squash --match-head-commit "${!sha:?}"'
deny  'gh pr merge 7 --squash --match-head-commit "${sha[0]:?}"'
deny  'gh pr merge 7 --squash --match-head-commit "${1:?}"'
deny  'gh pr merge 7 --squash --match-head-commit "${sha:+x}"'
deny  'gh pr merge 7 --squash --match-head-commit "${sha%%x}"'
deny  'gh pr merge 7 --squash --match-head-commit "${sha:?x y}"'
deny  'gh pr merge 7 --squash --match-head-commit "${sha:?`id`}"'
# --- spellings of gh and of the subcommand ----------------------------------------------------
deny  'command gh pr merge 7 --squash --match-head-commit "$sha"'
deny  '/usr/bin/gh pr merge 7 --squash --match-head-commit "$sha"'
deny  'gh pr me""rge 7 --squash --match-head-commit "$sha"'
deny  'gh -Ro/r pr merge 7 --squash --match-head-commit "$sha"'
deny  'gh pr merge -Ro/r 7 --squash --match-head-commit "$sha"'
deny  'bash -c '\''gh pr merge 7 --squash --match-head-commit "$sha"'\'''
deny  'eval "gh pr merge 7 --squash --match-head-commit \"\$sha\""'

exit "$fail"
