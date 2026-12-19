#!/usr/bin/env bash
# Adversarial round 2 for the ADR 0015 back-references (#388) and scripts/tests/adr-backrefs.test.sh.
# Part A checks the real ADRs: the reverse direction (every section pointer sits in a section ADR 0015's
# header lists), the amended ADRs' own header bullets, and the accuracy of the ADR 0009 pointers.
# Part B runs the check script against synthetic fixtures and expects it to catch a dropped header entry.
# shellcheck disable=SC2015
set -uo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
check=$root/scripts/tests/adr-backrefs.test.sh
adr=$root/docs/adr
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
fail=0
ok()  { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }

a15=$(compgen -G "$adr/0015-*.md" | head -n1)
header=$(awk '/^- Amends:/{f=1} f&&/^- (Constrains|Number):/{exit} f' "$a15" | tr '\n' ' ' | tr -s ' ')
# entry N: the "ADR N section(s) ... (" text of ADR 0015's Amends header, numbers only, one per line.
listed() { grep -oE "ADR $1 sections? [^(]*" <<<"$header" | head -n1 | sed 's/open risks.*//' | grep -oE '[0-9]+(\.[0-9]+)*' | tail -n +2; }
listed_risks() { grep -oE "ADR $1 sections? [^(]*" <<<"$header" | head -n1 | grep -oE 'open risks [0-9 and,]+' | grep -oE '[0-9]+'; }

# --- Part A: the real ADRs -----------------------------------------------------------------------
for n in 0004 0008 0009 0014; do
  f=$(compgen -G "$adr/$n-*.md" | head -n1)
  secs=$(listed "$n" | sort -u); risks=$(listed_risks "$n" | sort -u)

  # A1: the amended ADR's own header (before the first "## ") carries an "- Amended by ADR 0015" bullet,
  # and its section list is the one ADR 0015's header gives.
  hb=$(awk '/^## /{exit} /^- Amended by ADR 0015/{print; exit}' "$f")
  if [ -z "$hb" ]; then bad "ADR $n header has no '- Amended by ADR 0015' bullet"
  else
    hsecs=$(sed 's/^- Amended by ADR 0015 (#[0-9]*)://; s/(.*//; s/open risks.*//' <<<"$hb" | grep -oE '[0-9]+(\.[0-9]+)*' | grep -v '^0015$' | sort -u)
    [[ $hsecs == "$secs" ]] && ok "ADR $n header bullet lists the sections ADR 0015 lists" \
      || bad "ADR $n header bullet lists [$(tr '\n' ' ' <<<"$hsecs")], ADR 0015 lists [$(tr '\n' ' ' <<<"$secs")]"
  fi

  # A2 (reverse direction): every "> Amended by ADR 0015" line sits in a section, a parent of a section,
  # or an open risk that ADR 0015's header lists for this ADR.
  while IFS=$'\t' read -r ln where; do
    [ -n "$ln" ] || continue
    kind=${where%% *}; key=${where#* }
    if [[ $kind == risk ]]; then
      grep -qx "$key" <<<"$risks" && ok "ADR $n line $ln (open risk $key) is listed" \
        || bad "ADR $n line $ln points back from open risk $key, which ADR 0015's header does not list"
    elif grep -qxF "$key" <<<"$secs" || grep -q "^$key\." <<<"$secs"; then ok "ADR $n line $ln (section $key) is listed"
    else bad "ADR $n line $ln points back from section $key, which ADR 0015's header does not list"
    fi
  done < <(awk '
    /^## Open risks/ { risk = 1; sec = ""; next }
    /^## / { risk = 0 }
    risk && match($0, /^[0-9]+\. /) { cur = substr($0, 1, RLENGTH - 2); next }
    !risk && match($0, /^#+ [0-9]+(\.[0-9]+)*[ .]/) { s = $0; sub(/^#+ /, "", s); sub(/ .*/, "", s); sub(/\.$/, "", s); sec = s; next }
    !risk && match($0, /^\*\*[0-9]+(\.[0-9]+)*[ .]/) { s = $0; sub(/^\*\*/, "", s); sub(/ .*/, "", s); sub(/\.$/, "", s); sec = s; next }
    /^> Amended by ADR 0015/ { if (risk) printf "%d\trisk %s\n", NR, cur; else printf "%d\tsec %s\n", NR, sec }
  ' "$f")
done

# A3: ADR 0015's body names the open risks of ADR 0009 it amends; each is in the header.
while read -r r; do
  [ -n "$r" ] || continue
  grep -qx "$r" <<<"$(listed_risks 0009)" && ok "ADR 0009 open risk $r named in ADR 0015's body is in its header" \
    || bad "ADR 0015 body amends ADR 0009 open risk $r (\"ADR 0009 section 5.3, risks ...\"), its header lists risks [$(listed_risks 0009 | tr '\n' ' ')]"
done < <(grep -oE 'ADR 0009 section 5\.3, risks [0-9]+ and [0-9]+' "$a15" | grep -oE '[0-9]+ and [0-9]+$' | grep -oE '[0-9]+' | sort -u)

# A4: ADR 0015 section 4 makes two changes to ADR 0009 section 5.3: the proxy listener's own soft key, and the
# narrowing of the full-address tailnet key to direct sources on a tailnet-bound listener. The 5.3 pointer names both.
f09=$(compgen -G "$adr/0009-*.md" | head -n1)
p53=$(awk '/^\*\*5\.3 /{f=1; next} f && (/^#/ || /^\*\*5\.4/) {exit} f && /^> Amended by ADR 0015/ {print; exit}' "$f09")
grep -qi 'full.address' <<<"$p53" && ok "ADR 0009 5.3 pointer names the narrowed full-address key" \
  || bad "ADR 0009 5.3 pointer omits the full-address narrowing ADR 0015 section 4 makes: $p53"
# The peer key stays an address (or /64) on every listener but the proxy listener.
grep -q 'peer key of the scopes above is the listener' <<<"$p53" \
  && bad "ADR 0009 5.3 pointer says the peer key is the listener for every connection; ADR 0015 section 4 gives only the proxy listener its own key" \
  || ok "ADR 0009 5.3 pointer does not claim every peer key is the listener"

# A5: the loopback refusal for api.trusted_proxies holds only with remote.access = "tailscale" (ADR 0015 section 4).
p88=$(awk '/^\*\*8\.8 /{f=1; next} f && (/^#/ || /^\*\*8\.9/) {exit} f && /^> Amended by ADR 0015/ {print; exit}' "$f09")
if grep -q 'trusted_proxies' <<<"$p88"; then
  grep -q 'remote.access' <<<"$p88" && ok "ADR 0009 8.8 pointer states the condition of the loopback refusal" \
    || bad "ADR 0009 8.8 pointer states the trusted_proxies loopback refusal unconditionally: $p88"
fi

# --- Part B: synthetic fixtures for the check script ------------------------------------------------
t=$tmp/tree
fresh() {
  rm -rf "$t"; mkdir -p "$t/scripts/tests" "$t/docs/adr"
  cp "$check" "$t/scripts/tests/"
  printf '# 0015. Synthetic\n\n- Amends: ADR 0004 section 9 (x), ADR 0008 section 8 (y), ADR 0009 sections 5.3 and 8.7 and open risks 5 (z), ADR 0014 sections 2.1 and 3 (w).\n- Constrains: none.\n\nBody.\n' \
    >"$t/docs/adr/0015-synthetic.md"
  declare -A secs=([0004]="9" [0008]="8" [0009]="5.3 8.7" [0014]="2.1 3")
  for n in 0004 0008 0009 0014; do
    {
      printf '# %s. Synthetic\n\n- Amended by ADR 0015 (#372): sections %s.\n' "$n" "${secs[$n]}"
      for s in ${secs[$n]}; do printf '\n### %s. Section\n\n> Amended by ADR 0015 (#372): x.\n' "$s"; done
      if [[ $n == 0009 ]]; then printf '\n## Open risks and follow-ups\n\n5. **Risk.** text.\n\n> Amended by ADR 0015 (#372): y.\n6. Other.\n'; fi
    } >"$t/docs/adr/$n-synthetic.md"
  done
}
run() { out=$(bash "$t/scripts/tests/adr-backrefs.test.sh" 2>&1); rc=$?; }

fresh; run
[[ $rc == 0 ]] && ok "fixture baseline passes" || bad "fixture baseline fails ($rc: $out)"

# B1: a section dropped from ADR 0015's header while its pointer stays: the two directions disagree.
fresh; sed -i 's/sections 5.3 and 8.7/section 8.7/' "$t/docs/adr/0015-synthetic.md"; run
[[ $rc != 0 ]] && ok "a section dropped from the header (pointer kept) fails" || bad "0009 5.3 dropped from ADR 0015's header, its pointer kept, yet exit 0"

fresh; sed -i 's/ and open risks 5//' "$t/docs/adr/0015-synthetic.md"; run
[[ $rc != 0 ]] && ok "an open risk dropped from the header (pointer kept) fails" || bad "0009 open risk 5 dropped from ADR 0015's header, its pointer kept, yet exit 0"

# B2: the amended ADR's own "- Amended by ADR 0015" header bullet removed (section pointers kept).
fresh; sed -i '/^- Amended by ADR 0015/d' "$t/docs/adr/0014-synthetic.md"; run
[[ $rc != 0 ]] && ok "an amended ADR without its header bullet fails" || bad "ADR 0014 header bullet removed, yet exit 0"

exit "$fail"
