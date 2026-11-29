#!/usr/bin/env bash
# Adversarial tests (#128 round 4) of the pin in hook_pairing_gap (scripts/tests/lib/hook-pairing.sh).
# The pin hashes only the `-`/`+` lines of the normalised diff, without their positions. A mutant that keeps every
# installed line and every pinned added line in the same relative order, but MOVES pinned added lines across installed
# lines, produces the same text and therefore the same sha256. Two such mutants (pure moves, no new text):
#   - loop-header: the second loop's header (`idx=-1`, `for line ...`, `idx=...`, `read ...`) moved to just before the
#     final `done`: the policy body runs ONCE, on the last update only; a push of main followed by any other ref passes;
#   - dead-scan: the vault-scan loop moved after `exit 0`: the vault scan never runs, a hit is pushed.
# Each must be rejected by the pairing check. Mutants and the repository live in a temp dir only.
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

# Anchors: the second `idx=-1` (the policy loop header, 4 lines), the first one (the scan loop, 6 lines), the last `done`.
mapfile -t idxs < <(grep -n '^idx=-1$' "$staged" | cut -d: -f1)
last_done=$(grep -n '^done$' "$staged" | tail -n1 | cut -d: -f1)
exit_line=$(grep -n '^exit 0$' "$staged" | tail -n1 | cut -d: -f1)
[[ ${#idxs[@]} -eq 2 && -n "$last_done" && -n "$exit_line" ]] || { bad "anchors found in the staged hook"; exit 1; }
scan=${idxs[0]} pol=${idxs[1]}
sed -n "$((scan + 4))p" "$staged" | grep -q 'vault_scan_push' || { bad "anchor: the scan loop calls vault_scan_push"; exit 1; }

m_header=$tmp/loop-header
awk -v a="$pol" -v b="$((pol + 3))" -v d="$last_done" 'NR >= a && NR <= b { h = h $0 "\n"; next } NR == d { printf "%s", h } { print }' "$staged" >"$m_header"
m_scan=$tmp/dead-scan
awk -v a="$scan" -v b="$((scan + 5))" 'NR >= a && NR <= b { h = h $0 "\n"; next } { print } END { printf "%s", h }' "$staged" >"$m_scan"

export HOME=$tmp/home; mkdir -p "$HOME/.cargo/bin" "$HOME/.local/share/wardenlens"
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
unset WARDENLENS_ALLOW_REWRITE WARDENLENS_ALLOW_WORKFLOWS WARDENLENS_REQUIRE_VAULT
git init -q "$tmp/r"; git -C "$tmp/r" -c user.name=a -c user.email=a@example.invalid commit -q --allow-empty -m x
sha=$(git -C "$tmp/r" rev-parse HEAD)
z=0000000000000000000000000000000000000000
# shellcheck disable=SC2059 # the update lines are the format, the shas its arguments
run() { (cd "$tmp/r" && printf "$2" "$sha" "$z" "$sha" "$z" | bash "$1" origin >/dev/null 2>&1); }
main_then_feat='refs/heads/f %s refs/heads/main %s\nrefs/heads/f %s refs/heads/feat %s\n'
feat='refs/heads/f %s refs/heads/feat %s\n'

# Evidence (no vault): the staged hook refuses main-then-feat, the loop-header mutant lets it through.
run "$staged" "$main_then_feat"; s=$?
run "$m_header" "$main_then_feat"; m=$?
echo "note: main-then-feat: staged exit $s, loop-header mutant exit $m"
# Evidence (a vault and a scanner that always reports a hit): the staged hook refuses, the dead-scan mutant pushes.
: >"$HOME/.local/share/wardenlens/dev-vault.db"
printf '#!/usr/bin/env bash\nexit 1\n' >"$HOME/.cargo/bin/wardenlens"; chmod +x "$HOME/.cargo/bin/wardenlens"
run "$staged" "$feat"; s=$?
run "$m_scan" "$feat"; m=$?
echo "note: a vault hit: staged exit $s, dead-scan mutant exit $m"

for mm in "$m_header" "$m_scan"; do
  n=$(basename "$mm")
  bash -n "$mm" || { bad "mutant $n is valid bash"; continue; }
  g=$(hook_pairing_gap "$installed" "$mm")
  if [[ "$g" -gt 0 ]]; then ok "the pairing check rejects move mutant $n"; else bad "the pairing check rejects move mutant $n (gap $g)"; fi
done
exit $fail
