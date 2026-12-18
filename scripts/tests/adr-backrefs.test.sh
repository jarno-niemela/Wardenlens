#!/usr/bin/env bash
# Both directions of ADR 0015's amendments hold: every ADR its "Amends:" header
# names says "Amended by ADR 0015", and the ADR 0015 files named exist.
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
adr=$root/docs/adr
a15=$(compgen -G "$adr/0015-*.md" | head -n1)
fail=0
# The Amends: header entry runs from "- Amends:" to the next header bullet.
header=$(awk '/^- Amends:/{f=1} f&&/^- (Constrains|Number):/{exit} f' "$a15")
nums=$(grep -o 'ADR 00[0-9][0-9]' <<<"$header" | sort -u | awk '{print $2}')
[ -n "$nums" ] || { echo "FAIL no ADRs found in ADR 0015 Amends header"; exit 1; }
for n in $nums; do
  f=$(compgen -G "$adr/$n-*.md" | head -n1 || true)
  if [ -z "$f" ]; then echo "FAIL ADR $n named in ADR 0015 header has no file"; fail=1; continue; fi
  if grep -q 'Amended by ADR 0015' "$f"; then echo "ok   ADR $n points back"; else echo "FAIL ADR $n lacks 'Amended by ADR 0015'"; fail=1; fi
done
# The set must cover the ADRs the spike already back-referenced and these three.
for n in 0004 0008 0009 0014; do
  if grep -qx "$n" <<<"$nums"; then echo "ok   ADR $n listed in header"; else echo "FAIL ADR $n missing from ADR 0015 Amends header"; fail=1; fi
done
exit "$fail"
