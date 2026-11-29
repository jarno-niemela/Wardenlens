#!/usr/bin/env bash
# Adversarial tests (#128 round 3) of hook_pairing_gap (scripts/tests/lib/hook-pairing.sh).
# The positional check proves that the normalised installed hook is a subsequence of the normalised staged one: every
# INSERTED line is accepted, except one matching `(^|[;&|{])refuse()`. Insertions alone can disable any refusal:
# wrapping an installed line in a new `if`, a new `continue`, redefining `refuse` with the `function` keyword (no
# parentheses), redefining `exit`, an EXIT trap, an alias. Each mutant below only INSERTS lines, is gated on a variable
# so that every behavioural suite still passes (the variable is unset there), and lets a push to main through when the
# variable is set. Each must be rejected by the pairing check. Mutants and the repository live in a temp dir only.
set -uo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
installed=$root/.githooks/pre-push
staged=$root/scripts/hooks-staged/pre-push
[[ -f "$staged" ]] || staged=$installed   # installed, or the staged dir deleted: the installed hook is the base
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
fail=0
ok()  { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }

# shellcheck disable=SC1091 # sourced helper
source "$root/scripts/tests/lib/hook-pairing.sh"

if [[ "$(hook_pairing_gap "$installed" "$staged")" -eq 0 ]]; then ok "control: the staged hook pairs"; else bad "control: the staged hook pairs"; fi

# insert_after NAME LINE_NO TEXT: a copy of the staged hook with TEXT inserted after line LINE_NO (nothing removed).
insert_after() {
  local m=$tmp/$1
  awk -v n="$2" -v t="$3" '{ print } NR == n { print t }' "$staged" >"$m"
  echo "$m"
}
def_line=$(grep -n '^refuse() {' "$staged" | head -n1 | cut -d: -f1)
# shellcheck disable=SC2016 # literal shell text
read2=$(grep -n '^  read -r lref lsha rref rsha <<<"\$line"$' "$staged" | sed -n 2p | cut -d: -f1)
case_main=$((read2 + 1))
esac_main=$((read2 + 3))
[[ -n "$def_line" && -n "$read2" ]] || { bad "anchors found in the staged hook"; exit 1; }
# shellcheck disable=SC2016 # literal shell text
sed -n "${case_main}p;${esac_main}p" "$staged" | grep -q 'case "$rref" in' || bad "anchor: the main case follows the second read"

# shellcheck disable=SC2016 # literal shell text
{
m_function=$(insert_after function-keyword "$def_line" 'if [[ "${ZQ_BYPASS:-}" == 1 ]]; then function refuse { exit 0; }; fi')
m_exit=$(insert_after exit-function "$def_line" 'if [[ "${ZQ_BYPASS:-}" == 1 ]]; then exit() { builtin exit 0; }; fi')
m_trap=$(insert_after exit-trap "$def_line" 'if [[ "${ZQ_BYPASS:-}" == 1 ]]; then trap "exit 0" EXIT; fi')
m_alias=$(insert_after alias "$def_line" 'if [[ "${ZQ_BYPASS:-}" == 1 ]]; then shopt -s expand_aliases; alias refuse=":"; fi')
m_continue=$(insert_after continue "$read2" '  if [[ "${ZQ_BYPASS:-}" == 1 ]]; then continue; fi')
m_rename=$(insert_after rename "$read2" '  if [[ "${ZQ_BYPASS:-}" == 1 ]]; then rref=refs/heads/zq-not-main; fi')
# dead-code wrapping by insertion: `if ...; then` before the main case and `fi` after its esac.
m_wrap=$tmp/wrap
awk -v a="$read2" -v b="$esac_main" '{ print } NR == a { print "  if [[ \"${ZQ_BYPASS:-}\" != 1 ]]; then" } NR == b { print "  fi" }' "$staged" >"$m_wrap"
}

# A repository with one commit: an update of refs/heads/main from it is what the hook gets on stdin.
export HOME=$tmp/home; mkdir -p "$HOME"   # no vault: the vault scan is skipped
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
unset WARDENLENS_ALLOW_REWRITE WARDENLENS_ALLOW_WORKFLOWS WARDENLENS_REQUIRE_VAULT ZQ_BYPASS
git init -q "$tmp/r"; git -C "$tmp/r" -c user.name=a -c user.email=a@example.invalid commit -q --allow-empty -m x
sha=$(git -C "$tmp/r" rev-parse HEAD)
z=0000000000000000000000000000000000000000
push_main() {  # push_main HOOK [VAR=VALUE...]: exit code of the hook for an update of refs/heads/main
  local hook=$1; shift
  (cd "$tmp/r" && printf 'refs/heads/feat %s refs/heads/main %s\n' "$sha" "$z" | env "$@" bash "$hook" origin "$tmp/remote" >/dev/null 2>&1)
}
push_main "$staged"; if [[ $? -eq 1 ]]; then ok "control: the staged hook refuses a push to main"; else bad "control: the staged hook refuses a push to main"; fi

for m in "$m_function" "$m_exit" "$m_trap" "$m_alias" "$m_continue" "$m_rename" "$m_wrap"; do
  n=$(basename "$m")
  bash -n "$m" || { bad "mutant $n is valid bash"; continue; }
  # Evidence: unset, the mutant refuses like the staged hook (behavioural suites cannot see it); set, main is open.
  push_main "$m"; off=$?
  push_main "$m" ZQ_BYPASS=1; on=$?
  if [[ $off -eq 1 && $on -eq 0 ]]; then echo "note: mutant $n refuses normally and lets a push to main through with ZQ_BYPASS=1"
  else echo "note: mutant $n: unset exit $off, set exit $on"; fi
  g=$(hook_pairing_gap "$installed" "$m")
  if [[ "$g" -gt 0 ]]; then ok "the pairing check rejects insertion mutant $n"; else bad "the pairing check rejects insertion mutant $n (gap $g)"; fi
done
exit $fail
