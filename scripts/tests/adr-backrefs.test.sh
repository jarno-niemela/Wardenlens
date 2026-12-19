#!/usr/bin/env bash
# Both directions of ADR 0015's amendments hold, at section level (#388):
#  - every "ADR 00NN section(s) ..." entry of ADR 0015's "Amends:" header names an ADR file that exists;
#  - for every section (and open risk) the entry names, that section carries a line starting
#    "- Amended by ADR 0015" or "> Amended by ADR 0015" between its heading and the next heading;
#  - each listed ADR carries its own "- Amended by ADR 0015" header bullet (before its first "## " heading);
#  - reverse: every "> Amended by ADR 0015" line sits under a section (or a child of one) or an open risk
#    that ADR 0015's header lists for that ADR.
# An entry must sit on one line (a wrapped "ADR\n00NN" is not read, so the required list below fails).
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
adr=$root/docs/adr
a15=$(compgen -G "$adr/0015-*.md" | head -n1 || true)
[ -n "$a15" ] || { echo "FAIL no ADR 0015 file under $adr"; exit 1; }
fail=0
# The Amends: header entry runs from "- Amends:" to the next header bullet.
header=$(awk '/^- Amends:/{f=1} f&&/^- (Constrains|Number):/{exit} f' "$a15")
entries=$(grep -oE 'ADR 00[0-9]{2} sections? [^(]*' <<<"$header" || true)
[ -n "$entries" ] || { echo "FAIL no 'ADR 00NN section' entries in ADR 0015 Amends header"; exit 1; }
nums=$(grep -oE '^ADR 00[0-9]{2}' <<<"$entries" | sort -u | awk '{print $2}')

# has_pointer FILE KIND KEY: 0 when the section (KIND sec) or open risk (KIND risk) KEY has its pointer.
# Exit 0 found, 1 heading present without a pointer, 2 heading absent.
has_pointer() {
  awk -v kind="$2" -v key="$3" '
    BEGIN { esc = key; gsub(/\./, "\\.", esc) }
    kind == "risk" && /^## / { inrisk = ($0 ~ /^## Open risks/); if (!inrisk && start) exit }
    !start {
      if (kind == "sec" && $0 ~ ("^(#+ |\\*\\*)" esc "[ .]")) { start = 1; next }
      if (kind == "risk" && inrisk && $0 ~ ("^" esc "\\. ")) { start = 1; next }
      next
    }
    kind == "sec" && ($0 ~ /^#+ / || $0 ~ /^\*\*[0-9]+(\.[0-9]+)*[ .]/) { exit }
    kind == "risk" && ($0 ~ /^[0-9]+\. / || $0 ~ /^#/) { exit }
    /^(- |> )Amended by ADR 0015/ { found = 1; exit }
    END { if (!start) exit 2; exit !found }
  ' "$1"
}

# pointer_homes FILE: one "LINE<TAB>sec KEY" or "LINE<TAB>risk KEY" per "> Amended by ADR 0015" line.
pointer_homes() {
  awk '
    /^## Open risks/ { risk = 1; sec = ""; next }
    /^## / { risk = 0 }
    risk && match($0, /^[0-9]+\. /) { cur = substr($0, 1, RLENGTH - 2); next }
    !risk && match($0, /^#+ [0-9]+(\.[0-9]+)*[ .]/) { s = $0; sub(/^#+ /, "", s); sub(/ .*/, "", s); sub(/\.$/, "", s); sec = s; next }
    !risk && match($0, /^\*\*[0-9]+(\.[0-9]+)*[ .]/) { s = $0; sub(/^\*\*/, "", s); sub(/ .*/, "", s); sub(/\.$/, "", s); sec = s; next }
    /^> Amended by ADR 0015/ { if (risk) printf "%d\trisk %s\n", NR, cur; else printf "%d\tsec %s\n", NR, sec }
  ' "$1"
}

for n in $nums; do
  listed_secs=""; listed_risks=""
  f=$(compgen -G "$adr/$n-*.md" | head -n1 || true)
  if [ -z "$f" ]; then echo "FAIL ADR $n named in ADR 0015 header has no file"; fail=1; continue; fi
  if grep -qE '^(- |> )Amended by ADR 0015' "$f"; then echo "ok   ADR $n points back"; else echo "FAIL ADR $n lacks a line starting 'Amended by ADR 0015'"; fail=1; fi
  if awk '/^## /{exit} /^- Amended by ADR 0015/{found=1} END{exit !found}' "$f"; then
    echo "ok   ADR $n has its '- Amended by ADR 0015' header bullet"
  else
    echo "FAIL ADR $n header (before its first '## ') has no '- Amended by ADR 0015' bullet"; fail=1
  fi
  while IFS= read -r entry; do
    secpart=${entry#ADR "$n" }
    riskpart=""
    if [[ $secpart == *"open risks"* ]]; then riskpart=${secpart#*open risks}; secpart=${secpart%%open risks*}; fi
    for s in $(grep -oE '[0-9]+(\.[0-9]+)*' <<<"${secpart#* }" || true); do
      listed_secs+=" $s "
      rc=0; has_pointer "$f" sec "$s" || rc=$?
      case $rc in
        0) echo "ok   ADR $n section $s carries its pointer" ;;
        1) echo "FAIL ADR $n section $s has no 'Amended by ADR 0015' line before the next heading"; fail=1 ;;
        *) echo "FAIL ADR $n has no heading for section $s"; fail=1 ;;
      esac
    done
    for s in $(grep -oE '[0-9]+' <<<"$riskpart" || true); do
      listed_risks+=" $s "
      rc=0; has_pointer "$f" risk "$s" || rc=$?
      case $rc in
        0) echo "ok   ADR $n open risk $s carries its pointer" ;;
        1) echo "FAIL ADR $n open risk $s has no 'Amended by ADR 0015' line" ; fail=1 ;;
        *) echo "FAIL ADR $n has no open risk $s"; fail=1 ;;
      esac
    done
  done < <(grep -E "^ADR $n " <<<"$entries")
  # Reverse direction: every pointer line must sit in a listed section (or a child of one) or a listed risk.
  while IFS=$'\t' read -r ln where; do
    [ -n "$ln" ] || continue
    kind=${where%% *}; key=${where#* }
    if [[ $kind == risk ]]; then
      if [[ $listed_risks == *" $key "* ]]; then echo "ok   ADR $n line $ln (open risk $key) is listed"
      else echo "FAIL ADR $n line $ln points back from open risk $key, which ADR 0015's header does not list"; fail=1; fi
    else
      hit=0
      for l in $listed_secs; do [[ $key == "$l" || $l == "$key".* ]] && hit=1; done
      if [ "$hit" = 1 ]; then echo "ok   ADR $n line $ln (section $key) is listed"
      else echo "FAIL ADR $n line $ln points back from section ${key:-<none>}, which ADR 0015's header does not list"; fail=1; fi
    fi
  done < <(pointer_homes "$f")
done
# The set must cover the ADRs the spike already back-referenced and these three.
for n in 0004 0008 0009 0014; do
  if grep -qx "$n" <<<"$nums"; then echo "ok   ADR $n listed in header"; else echo "FAIL ADR $n missing from ADR 0015 Amends header"; fail=1; fi
done
exit "$fail"
